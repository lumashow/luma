//! Share is a route of the picker rather than a dialog of its own, because
//! "who can open this room" is a question about the catalogue the card
//! already is.

use std::future::Future;

use luma_core::{LibraryError, Luma};
use rune::Tx;

use super::{Route, Sharing, current, display_code, picker, picker_mut, shareable, sync_overlay};

pub(crate) fn primary_key(sharing: &Sharing) -> &'static str {
    if sharing.venue.share_code.is_some() {
        "copy-share-code"
    } else {
        "create-share-code"
    }
}

pub(crate) fn focus_primary(s: &mut Luma, tx: &mut Tx) {
    if let Some(sharing) = picker(s).and_then(|state| state.sharing.as_ref()) {
        tx.focus(primary_key(sharing), true);
    }
}

pub(crate) fn share_active(s: &mut Luma, tx: &mut Tx) {
    let id = picker(s).and_then(|state| {
        state
            .shown
            .get(state.active)
            .filter(|venue| shareable(venue))
            .map(|venue| venue.id.clone())
    });
    if let Some(id) = id {
        show(s, &id, tx);
    }
}

pub(crate) fn show(s: &mut Luma, venue_id: &str, _tx: &mut Tx) {
    let Some(state) = picker_mut(s) else {
        return;
    };
    let Some(venue) = state
        .venues
        .iter()
        .find(|venue| venue.id == venue_id && shareable(venue))
        .cloned()
    else {
        return;
    };
    state.sharing = Some(Sharing::new(venue));
    state.go(Route::Share);
    sync_overlay(s);
    load_members(s, venue_id.to_owned());
}

pub(crate) fn load_members(s: &mut Luma, venue_id: String) {
    let Some(state) = picker(s) else {
        return;
    };
    let generation = state.generation;
    let pending = s.library.venue_members(&venue_id);
    s.spawn(pending, move |s, result, _| {
        let Some(state) = current(s, generation) else {
            return;
        };
        let Some(sharing) = state
            .sharing
            .as_mut()
            .filter(|sharing| sharing.venue.id == venue_id)
        else {
            return;
        };
        sharing.members = Some(result.map_err(|error| {
            log::warn!("could not read who has the venue: {error}");
        }));
    });
}

pub(crate) fn rotate_code(s: &mut Luma) {
    let Some(venue_id) = begin_write(s) else {
        return;
    };
    let pending = s.library.rotate_share_code(&venue_id);
    finish_write(s, venue_id, async move { pending.await.map(Some) });
}

pub(crate) fn revoke_code(s: &mut Luma) {
    let Some(venue_id) = begin_write(s) else {
        return;
    };
    let pending = s.library.revoke_share_code(&venue_id);
    finish_write(s, venue_id, async move { pending.await.map(|()| None) });
}

fn begin_write(s: &mut Luma) -> Option<String> {
    let sharing = picker_mut(s)?
        .sharing
        .as_mut()
        .filter(|sharing| !sharing.busy)?;
    sharing.busy = true;
    sharing.refused = None;
    sharing.confirm_remove = None;
    Some(sharing.venue.id.clone())
}

fn finish_write(
    s: &mut Luma,
    venue_id: String,
    pending: impl Future<Output = Result<Option<String>, LibraryError>> + Send + 'static,
) {
    let Some(state) = picker(s) else {
        return;
    };
    let generation = state.generation;
    s.spawn(pending, move |s, result, _| {
        let Some(state) = current(s, generation) else {
            return;
        };
        let Some(sharing) = state
            .sharing
            .as_mut()
            .filter(|sharing| sharing.venue.id == venue_id)
        else {
            return;
        };
        sharing.busy = false;
        match result {
            Ok(code) => {
                sharing.venue.share_code = code.clone();
                sharing.copied = false;
                // The list's copy of the venue too, so Back shows the same
                // code the next Share will.
                state.venues = state
                    .venues
                    .iter()
                    .cloned()
                    .map(|mut venue| {
                        if venue.id == venue_id {
                            venue.share_code = code.clone();
                        }
                        venue
                    })
                    .collect::<Vec<_>>()
                    .into();
            }
            Err(error) => {
                log::warn!("could not change the invite code: {error}");
                sharing.refused = Some("The invite code was not changed");
            }
        }
    });
}

pub(crate) fn copy_code(s: &mut Luma, tx: &mut Tx) {
    let Some(sharing) = picker_mut(s).and_then(|state| state.sharing.as_mut()) else {
        return;
    };
    let Some(code) = display_code(&sharing.venue) else {
        return;
    };
    tx.copy(code);
    sharing.copied = true;
}

pub(crate) fn remove_member(s: &mut Luma, uid: &str) {
    let Some(state) = picker_mut(s) else {
        return;
    };
    let generation = state.generation;
    let Some(sharing) = state.sharing.as_mut() else {
        return;
    };
    if sharing.confirm_remove.as_deref() != Some(uid) {
        sharing.confirm_remove = Some(uid.to_owned());
        return;
    }
    sharing.confirm_remove = None;
    sharing.refused = None;
    let venue_id = sharing.venue.id.clone();
    let pending = s.library.remove_venue_member(&venue_id, uid);
    s.spawn(pending, move |s, result, _| {
        if current(s, generation).is_none() {
            return;
        }
        if let Err(error) = result {
            log::warn!("could not remove a member: {error}");
            if let Some(sharing) = picker_mut(s).and_then(|state| state.sharing.as_mut()) {
                sharing.refused = Some("That person still has the venue");
            }
        }
        load_members(s, venue_id);
    });
}
