//! Nothing in Luma opens without a principal: every row a person makes is
//! owned, and the cloud is what the app is for.

use std::time::{Duration, Instant};

use luma_core::shell::Gate;
use luma_core::{Event, Luma};
use rune::Tx;

use crate::{about_you, me, me_mut, pick_agent, picker, signin, terms};

/// How long a sign-in waits for its first download before opening on what
/// is here: the limit that keeps a connection that never comes from being a
/// splash that never leaves.
const FIRST_SYNC_LIMIT: Duration = Duration::from_secs(12);

#[derive(Default)]
pub(crate) struct Door {
    /// An answer for the account before it must not close the next account's
    /// page.
    pub(crate) generation: u64,
    pub(crate) refreshing_session: bool,
    pub(crate) refresh_failed: bool,
    pub(crate) restoring_venue: bool,
    pub(crate) sign_in: Option<signin::SignIn>,
    pub(crate) terms: Option<terms::Terms>,
    pub(crate) pick_agent: Option<pick_agent::PickAgent>,
    pub(crate) about_you: Option<about_you::AboutYou>,
}

/// A settings-owned `UpdateRequired` stays up over the pages after sign-in.
pub(crate) fn derive_gate(s: &mut Luma) {
    let door = &me(s).door;
    let gate = if door.refreshing_session {
        Some(Gate::Splash("Signing in"))
    } else if door.refresh_failed {
        Some(Gate::RefreshError)
    } else if door.restoring_venue {
        Some(Gate::Splash("Loading"))
    } else if let Some(state) = &door.sign_in {
        Some(Gate::SignIn {
            expired: state.expired,
        })
    } else if s.shell.gate == Some(Gate::UpdateRequired) {
        Some(Gate::UpdateRequired)
    } else if door.terms.is_some() {
        Some(Gate::Terms)
    } else if door.pick_agent.is_some() {
        Some(Gate::PickAgent)
    } else if door.about_you.is_some() {
        Some(Gate::AboutYou)
    } else {
        None
    };
    s.shell.gate = gate;
}

pub(crate) fn launch(s: &mut Luma) {
    if s.library.user_id().is_some() {
        enter(s);
    } else if s.library.lapsed().is_some() {
        refresh_session(s);
    } else {
        raise_sign_in(s, false);
    }
    // The backend learns a stored session is gone for good from the sync
    // loop, a refresh refused as spent or revoked; nothing it could retry
    // would change the answer, so the only door left is a new sign-in.
    let revoked = s.library.session_revoked();
    s.watch(revoked, |s, (), tx| show_sign_in(s, true, tx));
    derive_gate(s);
}

/// Whoever signs in next starts from an empty shell. Every area drops its
/// own state on [`Event::SignedOut`].
pub(crate) fn show_sign_in(s: &mut Luma, expired: bool, tx: &mut Tx) {
    if me(s).door.sign_in.is_some() {
        return;
    }
    s.workspace = Default::default();
    s.venues = Default::default();
    s.shell.overlay = None;
    s.shell.settings_open = false;
    {
        let me = me_mut(s);
        me.picker = None;
        me.menu = false;
        me.arriving = None;
        me.open = None;
        me.saved = Default::default();
    }
    raise_sign_in(s, expired);
    derive_gate(s);
    s.emit(Event::SignedOut, tx);
}

fn raise_sign_in(s: &mut Luma, expired: bool) {
    let door = &mut me_mut(s).door;
    door.terms = None;
    door.about_you = None;
    door.pick_agent = None;
    door.generation = door.generation.wrapping_add(1);
    door.sign_in = Some(signin::SignIn::new(door.generation, expired));
}

/// The one wait at launch that has to finish before the app knows whose
/// library this is, so it stands behind the splash: a person whose token
/// merely expired should not be asked for a code they do not need.
pub(crate) fn refresh_session(s: &mut Luma) {
    let door = &mut me_mut(s).door;
    if door.refreshing_session {
        return;
    }
    door.refresh_failed = false;
    door.refreshing_session = true;
    derive_gate(s);
    let pending = s.library.refresh_session();
    s.spawn(pending, |s, result, tx| {
        me_mut(s).door.refreshing_session = false;
        match result {
            Ok(Some(_)) => enter(s),
            Ok(None) => show_sign_in(s, true, tx),
            Err(error) => {
                log::warn!("the stored session could not be refreshed: {error}");
                me_mut(s).door.refresh_failed = true;
            }
        }
        derive_gate(s);
    });
}

pub(crate) fn sign_in_again(s: &mut Luma, tx: &mut Tx) {
    me_mut(s).door.refresh_failed = false;
    show_sign_in(s, false, tx);
    derive_gate(s);
}

pub(crate) fn sign_out(s: &mut Luma) {
    if s.shell.signing_out {
        return;
    }
    s.shell.signing_out = true;
    let pending = s.library.sign_out();
    s.spawn(pending, |s, result, tx| {
        s.shell.signing_out = false;
        // Signed out is the interval before the next sign-in, not a state
        // the shell shows: the library is nobody's now.
        match result {
            Ok(()) => show_sign_in(s, false, tx),
            // Pressed from a menu that has since closed: a report that lived
            // only where it was pressed would be a gesture that silently did
            // nothing.
            Err(error) => s.report_failure("Could not sign out", error),
        }
    });
}

pub(crate) fn left_the_gate(s: &mut Luma) -> bool {
    let door = &mut me_mut(s).door;
    if door.sign_in.is_some() {
        door.restoring_venue = false;
        return true;
    }
    false
}

pub(crate) fn enter(s: &mut Luma) {
    me_mut(s).door.restoring_venue = true;
    derive_gate(s);
    let pending = s.library.get_session_item(&s.account_key(terms::PENDING));
    let questions = s
        .library
        .get_session_item(&s.account_key(about_you::PENDING));
    let owed = async move {
        // A store that cannot be read owes nothing: the server was asked at
        // the sign-in, and a launch must not hang on this.
        let terms = pending.await.ok().flatten().is_some();
        let questions = questions.await.ok().flatten().is_some();
        (terms, questions)
    };
    s.spawn(owed, |s, (terms_owed, questions_owed), _| {
        if left_the_gate(s) {
            return derive_gate(s);
        }
        if terms_owed {
            terms::show(s);
        } else if questions_owed {
            about_you::show(s, false);
        } else {
            restore_venue(s);
            about_you::note_owed(s);
        }
        derive_gate(s);
    });
}

/// The page is marked owed before the server is asked, so there is no moment
/// at which quitting skips it. An answer that never arrives is "not
/// accepted": accepting twice is harmless, and passing someone who never
/// accepted is not.
pub(crate) fn enter_after_sign_in(s: &mut Luma) {
    me_mut(s).door.restoring_venue = true;
    derive_gate(s);
    let key = s.account_key(terms::PENDING);
    let marked = s.library.set_session_item(&key, "1");
    let asked = s.library.terms_accepted(terms::VERSION);
    let answer = async move {
        if let Err(error) = marked.await {
            log::warn!("could not mark the terms as owed: {error}");
        }
        asked.await
    };
    s.spawn(answer, move |s, accepted, _| {
        if left_the_gate(s) {
            return derive_gate(s);
        }
        match accepted {
            Ok(true) => terms::settled(s, &key),
            Ok(false) => terms::show(s),
            Err(error) => {
                log::warn!("could not ask whether the terms were accepted: {error}");
                terms::show(s);
            }
        }
        derive_gate(s);
    });
}

/// The terms are settled for an account that has just signed in: ask
/// whether it has been asked about itself, and ask it if not. An answer that
/// never arrives lets the account through; the next launch asks again.
pub(crate) fn enter_past_terms(s: &mut Luma) {
    me_mut(s).door.restoring_venue = true;
    derive_gate(s);
    let asked = s.library.about_you_asked();
    s.spawn(asked, |s, asked, _| {
        if left_the_gate(s) {
            return derive_gate(s);
        }
        me_mut(s).door.restoring_venue = false;
        match asked {
            Ok(false) => about_you::show(s, true),
            Ok(true) => restore_venue_once_synced(s),
            Err(error) => {
                log::warn!("could not ask whether the account was asked about itself: {error}");
                restore_venue_once_synced(s);
            }
        }
        derive_gate(s);
    });
}

/// A library that sync has not finished filling is not shown as it stands. A
/// build at a new data format clears its copy and downloads it again, so the
/// launch after such an update finds no venues, or not the one that was
/// open: the splash holds for the download, as it does after a sign-in, and
/// an ordinary launch, whose venues are on disk, does not wait at all.
pub(crate) fn restore_venue(s: &mut Luma) {
    picker::restore_venue_after(s, false);
}

/// After a sign-in the library was cleared at the sign-out and is still on
/// its way down, so the splash holds until the first download has landed.
/// Read before then, an account with venues looks like one with none.
pub(crate) fn restore_venue_once_synced(s: &mut Luma) {
    if !s.library.cloud_sync_enabled() {
        return picker::restore_venue_after(s, true);
    }
    me_mut(s).door.restoring_venue = true;
    derive_gate(s);
    poll_first_sync(s, Instant::now());
}

fn poll_first_sync(s: &mut Luma, started: Instant) {
    let pending = s.library.sync_status();
    s.spawn(pending, move |s, status, _| {
        if me(s).door.sign_in.is_some() {
            me_mut(s).door.restoring_venue = false;
            return derive_gate(s);
        }
        let caught_up = status.is_ok_and(|status| status.caught_up);
        if caught_up || started.elapsed() >= FIRST_SYNC_LIMIT {
            picker::restore_venue_after(s, true);
            return derive_gate(s);
        }
        s.after(Duration::from_millis(200), move |s, _| {
            poll_first_sync(s, started);
        });
    });
}
