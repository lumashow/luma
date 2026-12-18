use std::borrow::Cow;

use luma_core::{Event, Luma};
use luma_ui::float::{self, RowState};
use luma_ui::node::{AgentNode as _, Role};
use rune::{El, GrowthSpec, ScrollSpec, Tx, col, el};

use super::rows::{empty_body, loading_body, retry_body, track_row, track_title};
use super::{AddTracks, Purpose, dialog, dialog_mut};
use crate::tracks::{page, tracks_landed};

pub(super) fn pick_library_track(s: &mut Luma, track_id: String, tx: &mut Tx) {
    let Some(purpose) = dialog(s).map(|state| state.purpose) else {
        return;
    };
    match purpose {
        Purpose::PlayVirtual => {
            super::close(s, tx);
            s.emit(Event::PlayVirtual(track_id), tx);
        }
        Purpose::AddSource => super::deck_sources::play_on_new_source(s, &track_id, tx),
        Purpose::AddToVenue => add_track_to_venue(s, track_id),
    }
}

pub(super) fn refresh_open_track_browser(s: &mut Luma) {
    let Some(state) = dialog_mut(s) else {
        return;
    };
    state.browser_generation = state
        .browser_generation
        .checked_add(1)
        .expect("track browser generation exhausted");
    state.browser_loaded = false;
    state.browser_failed = false;
    let (instance, generation) = (state.instance, state.browser_generation);
    let pending = s.library.all_tracks();
    s.spawn(pending, move |s, result, _tx| {
        let Some(state) = dialog_mut(s)
            .filter(|state| state.instance == instance && state.browser_generation == generation)
        else {
            return;
        };
        state.browser_loaded = true;
        match result {
            Ok(rows) => {
                state.browser_rows = rows.into();
                state.refilter_browser();
            }
            Err(error) => {
                log::warn!("Could not load the library's tracks: {error}");
                state.browser_failed = true;
            }
        }
    });
}

/// The cursor goes back to the top: the row that was under it belonged to the
/// previous result set.
pub(super) fn add_tracks_filter_changed(s: &mut Luma, tx: &mut Tx) {
    if let Some(state) = dialog_mut(s) {
        state.refilter_browser();
        state.browser_active = 0;
        tx.scroll_to_y("library/all-luma-tracks-scroll", 0.0);
    }
}

fn add_track_to_venue(s: &mut Luma, track_id: String) {
    let Some(state) = dialog(s) else {
        return;
    };
    let (instance, venue_id) = (state.instance, state.venue_id.clone());
    let Some(venue_generation) = page(s)
        .filter(|tracks| tracks.venue_id() == venue_id)
        .map(crate::tracks::Tracks::load_generation)
    else {
        return;
    };
    let pending = s.library.ensure_track_in_venue(&track_id, &venue_id, None);
    s.spawn(pending, move |s, added, _tx| {
        let still_open = |s: &Luma| dialog(s).is_some_and(|state| state.instance == instance);
        match added {
            Ok(_) => {
                let rows = s.library.tracks(&venue_id);
                s.spawn(rows, move |s, rows, tx| {
                    if let Ok(rows) = rows {
                        tracks_landed(s, &venue_id, venue_generation, Ok(rows), tx);
                    }
                    if dialog(s).is_some_and(|state| state.instance == instance) {
                        super::close(s, tx);
                    }
                });
            }
            Err(error) => {
                if still_open(s) {
                    s.report_failure("Could not add the track to this venue", error);
                }
            }
        }
    });
}

pub(super) fn row_key(track_id: &str) -> String {
    format!("library/add-track-{track_id}")
}

pub(super) fn track_browser(s: &Luma, state: &AddTracks) -> El {
    if state.browser_failed {
        return retry_body(
            "Could not load the tracks".to_string(),
            |s: &mut Luma, _: &mut Tx| refresh_open_track_browser(s),
            None,
        );
    }
    if !state.browser_loaded {
        return loading_body("library/add-tracks-browser-skeleton", "Loading all tracks…");
    }
    if state.browser_shown.is_empty() {
        // Distinct from the track list's "No tracks imported", which is about
        // one venue: this list is the whole library, and a driver (or a
        // reader) needs to be able to tell the two sentences apart.
        return empty_body(if state.browser_query().is_empty() {
            "No tracks in your library"
        } else {
            "No matching tracks"
        });
    }
    let _ = s;
    float::viewport().child(
        col()
            .key("library/all-luma-tracks-scroll")
            .w_full()
            .h_full()
            .min_h(0.0)
            .scroll(ScrollSpec::default())
            .px(8.0)
            .child(
                col()
                    .key("library/all-luma-tracks")
                    .w_full()
                    .growth(GrowthSpec::default())
                    .virtual_rows(
                        state.browser_shown.len(),
                        super::rows::ROW_HEIGHT,
                        |s: &Luma, index| {
                            Cow::Owned(
                                dialog(s)
                                    .and_then(|state| state.browser_shown.get(index))
                                    .map_or_else(String::new, |track| row_key(&track.id)),
                            )
                        },
                        |s: &Luma, index| {
                            let Some(state) = dialog(s) else {
                                return el();
                            };
                            let Some(track) = state.browser_shown.get(index) else {
                                return el();
                            };
                            let id = track.id.clone();
                            let title = track_title(track);
                            track_row(
                                s,
                                RowState::of(false, index == state.browser_active),
                                &row_key(&track.id),
                                track.album_art_path.as_deref(),
                                &title,
                                track.artist.as_deref(),
                                false,
                            )
                            .on_press_tx(move |s: &mut Luma, tx| {
                                pick_library_track(s, id.clone(), tx)
                            })
                            .agent_node(Role::Row, title)
                        },
                    )
                    .virtual_rows_version(state.version),
            ),
    )
}
