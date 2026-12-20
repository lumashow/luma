//! Every route puts its question in the header, as the track palette does:
//! choosing a venue and choosing a track are the same gesture. A route whose
//! header emptied out on the way to creating something would make the routes
//! feel like separate screens rather than one picker with modes.

use std::rc::Rc;
use std::time::Duration;

use luma_core::keymap::context;
use luma_core::shell::AreaOverlay;
use luma_core::workspace::{Mode, Target};
use luma_core::{Event, LibraryError, Luma};
use luma_lib::models::venues::{Venue, VenueMember, display_share_code, normalize_share_code};
use luma_ui::dialog::morph::{self, MorphDialog, MorphSize, RouteDescriptor};
use luma_ui::text_input::TextInput;
use rune::Tx;

use crate::{door, me, me_mut, picker_overlay_up, saved_venues};

mod share;
mod view;

pub(crate) use view::keys_for;
pub use view::welcome_page;

/// Kept on the device, not synced: each machine reopens its own place.
pub(crate) const LAST_VENUE: &str = "last-venue";
/// The one size every route takes. The routes are the same object a step
/// apart, so the card never resizes and the morph spends its whole span on
/// the content instead of the frame.
const PICKER_SIZE: MorphSize = MorphSize::new(680.0, 460.0);
/// The example in every place a code is described, so the placeholder and the
/// prose cannot disagree about what a code looks like.
const EXAMPLE_CODE: &str = "K7M4-Q9TX";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Route {
    Browse,
    Create,
    Join,
    Share,
}

impl Route {
    fn descriptor(self) -> RouteDescriptor<Self> {
        RouteDescriptor::exact(self, PICKER_SIZE.width, PICKER_SIZE.height)
            .with_transition(morph::direction(self != Self::Browse))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Entry {
    Create,
    Join,
    Share(String),
}

impl Entry {
    fn route(&self) -> Route {
        match self {
            Self::Create => Route::Create,
            Self::Join => Route::Join,
            Self::Share(_) => Route::Share,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Chord {
    Create,
    Join,
    Share,
    CopyCode,
}

pub(crate) struct Sharing {
    pub(crate) venue: Venue,
    pub(crate) members: Option<Result<Vec<VenueMember>, ()>>,
    pub(crate) busy: bool,
    pub(crate) refused: Option<&'static str>,
    pub(crate) copied: bool,
    pub(crate) confirm_remove: Option<String>,
}

impl Sharing {
    fn new(venue: Venue) -> Self {
        Self {
            venue,
            members: None,
            busy: false,
            refused: None,
            copied: false,
            confirm_remove: None,
        }
    }
}

/// `loaded` is deliberately separate from `venues`: an empty catalogue is
/// onboarding, not the first frame of every read.
pub(crate) struct VenuePicker {
    generation: u64,
    pub(crate) venues: Rc<[Venue]>,
    pub(crate) shown: Rc<[Venue]>,
    pub(crate) loaded: bool,
    pub(crate) load_failed: bool,
    morph: MorphDialog<Route>,
    pub(crate) create_failed: bool,
    pub(crate) creating: bool,
    pub(crate) join_error: Option<String>,
    pub(crate) joining: bool,
    pub(crate) sharing: Option<Sharing>,
    /// Back from the route it entered at closes the dialog: the menu is the
    /// list it came from.
    entry: Option<Entry>,
    pub(crate) search: TextInput,
    pub(crate) name: TextInput,
    pub(crate) code: TextInput,
    /// Not a selection: opening a venue is the only thing this list does.
    pub(crate) active: usize,
}

impl VenuePicker {
    fn loading(generation: u64, entry: Option<Entry>) -> Self {
        Self {
            generation,
            venues: Rc::from(Vec::new()),
            shown: Rc::from(Vec::new()),
            loaded: false,
            load_failed: false,
            morph: MorphDialog::new(Route::Browse.descriptor()),
            create_failed: false,
            creating: false,
            join_error: None,
            joining: false,
            sharing: None,
            entry,
            search: TextInput::search("Search venues…"),
            name: TextInput::search("Venue name"),
            code: TextInput::search(format!("Invite code, like {EXAMPLE_CODE}")),
            active: 0,
        }
    }

    pub(crate) fn morph(&self) -> &MorphDialog<Route> {
        &self.morph
    }

    pub(crate) fn route(&self) -> Route {
        *self.morph.target_key()
    }

    pub(crate) fn welcoming(&self) -> bool {
        self.loaded && !self.load_failed && self.venues.is_empty()
    }

    pub(crate) fn asking(&self) -> bool {
        self.route() != Route::Browse
    }

    fn finish(&mut self, venues: Vec<Venue>) {
        self.venues = venues.into();
        self.loaded = true;
        self.load_failed = false;
        let shared = match &self.entry {
            Some(Entry::Share(id)) => self
                .venues
                .iter()
                .find(|venue| &venue.id == id && shareable(venue))
                .cloned(),
            _ => None,
        };
        let route = if let Some(venue) = shared {
            self.sharing = Some(Sharing::new(venue));
            Route::Share
        } else if self.entry == Some(Entry::Join) {
            Route::Join
        } else if self.entry == Some(Entry::Create) {
            Route::Create
        } else {
            Route::Browse
        };
        // The first route is decided by what the catalogue turned out to
        // hold; morphing away from a route nobody saw is motion with nothing
        // behind it.
        self.go(route);
        self.refilter();
    }

    fn refresh(&mut self, venues: Vec<Venue>) {
        let active = self.shown.get(self.active).map(|venue| venue.id.clone());
        self.venues = venues.into();
        self.refilter();
        if let Some(index) =
            active.and_then(|id| self.shown.iter().position(|venue| venue.id == id))
        {
            self.active = index;
        }
        if let Some(sharing) = self.sharing.as_mut()
            && let Some(venue) = self
                .venues
                .iter()
                .find(|venue| venue.id == sharing.venue.id)
        {
            if venue.share_code != sharing.venue.share_code {
                sharing.copied = false;
            }
            sharing.venue = venue.clone();
        }
    }

    fn fail(&mut self, cause: impl std::fmt::Display) {
        log::warn!("could not read the venues: {cause}");
        self.loaded = true;
        self.load_failed = true;
        self.shown = Rc::from(Vec::new());
    }

    // Focus moves into a route when its flight lands: the arriving
    // route takes no input until then, so a change only clears the fields and
    // `on_frame` focuses the route it lands on.
    fn go(&mut self, route: Route) {
        match self.morph.request(route.descriptor()) {
            morph::RouteRequest::Unchanged => self.focus_route(),
            _ => {
                self.search.blur();
                self.name.blur();
                self.code.blur();
            }
        }
    }

    fn refilter(&mut self) {
        self.active = 0;
        let query = self.search.text().trim().to_lowercase();
        self.shown = self
            .venues
            .iter()
            .filter(|venue| {
                query.is_empty()
                    || venue.name.to_lowercase().contains(&query)
                    || venue
                        .description
                        .as_deref()
                        .is_some_and(|description| description.to_lowercase().contains(&query))
            })
            .cloned()
            .collect::<Vec<_>>()
            .into();
    }

    fn focus_route(&mut self) {
        self.search.blur();
        self.name.blur();
        self.code.blur();
        match self.route() {
            Route::Browse if !self.venues.is_empty() => self.search.focus(),
            Route::Create => self.name.focus(),
            Route::Join => self.code.focus(),
            Route::Browse | Route::Share => {}
        }
    }
}

pub(crate) fn shareable(venue: &Venue) -> bool {
    venue.capability.manage
}

/// The server keeps no profile another account may read, so a member is the
/// start of their account id.
pub(crate) fn member_name(member: &VenueMember) -> String {
    if member.is_you {
        "You".into()
    } else {
        format!("Account {}", member.uid.chars().take(8).collect::<String>())
    }
}

fn prose(error: &LibraryError) -> String {
    error.prose()
}

pub(crate) fn picker(s: &Luma) -> Option<&VenuePicker> {
    me(s).picker.as_ref()
}

pub(crate) fn picker_mut(s: &mut Luma) -> Option<&mut VenuePicker> {
    me_mut(s).picker.as_mut()
}

fn current(s: &mut Luma, generation: u64) -> Option<&mut VenuePicker> {
    picker_mut(s).filter(|state| state.generation == generation)
}

pub(crate) fn is_up(s: &Luma) -> bool {
    picker_overlay_up(s)
}

fn next_generation(s: &mut Luma) -> u64 {
    let me = me_mut(s);
    me.picker_generation = me.picker_generation.wrapping_add(1);
    me.picker_generation
}

pub fn sync_overlay(s: &mut Luma) {
    if s.shell
        .overlay
        .as_ref()
        .is_some_and(|overlay| matches!(overlay.context(), context::MVR | context::QUIT_SYNC))
    {
        return;
    }
    let wanted = picker(s).is_some_and(|state| !(state.welcoming() && !state.asking()));
    let up = picker_overlay_up(s);
    if wanted && !up {
        s.open_overlay(AreaOverlay {
            context: context::VENUES,
            view: view::card,
            dismiss: Some(dismiss),
        });
    } else if !wanted && up {
        s.shell.overlay = None;
    }
}

pub(crate) fn on_frame(s: &mut Luma, now: f64, tx: &mut Tx) -> bool {
    let reduced = luma_core::runtime::Runtime::with(|runtime| runtime.reduced_motion);
    let Some(state) = picker_mut(s) else {
        return false;
    };
    let changed = state.morph.tick(now, reduced, tx);
    match state.morph.take_focus_after_commit() {
        Some(Route::Share) => share::focus_primary(s, tx),
        Some(_) => state.focus_route(),
        None => {}
    }
    changed
}

fn close(s: &mut Luma) {
    me_mut(s).picker = None;
    sync_overlay(s);
}

/// Escape and the scrim. With no venue open the picker cannot close, so a
/// form steps back to the list, or to the welcome page.
fn dismiss(s: &mut Luma, tx: &mut Tx) {
    if s.venues.current().is_none() && me(s).open.is_none() {
        let route = picker(s).map(VenuePicker::route);
        match route {
            Some(Route::Create) => cancel_create(s, tx),
            Some(Route::Join) => cancel_join(s, tx),
            _ => {}
        }
        return;
    }
    close(s);
}

/// `waited` says the first download has been waited for already, so what is
/// here now is what there is to show.
pub(crate) fn restore_venue_after(s: &mut Luma, waited: bool) {
    me_mut(s).door.restoring_venue = true;
    let generation = next_generation(s);
    me_mut(s).picker = Some(VenuePicker::loading(generation, None));
    sync_overlay(s);
    let venues = s.library.venues();
    let key = s.account_key(LAST_VENUE);
    let remembered = s.library.get_session_item(&key);
    // Whether a venue missing from the catalogue is gone, or only not here
    // yet: without sync, the local database is all there is.
    let synced = s
        .library
        .cloud_sync_enabled()
        .then(|| s.library.sync_status());
    let saved_venues = saved_venues::read(s);
    let reads = async move {
        let venues = venues.await;
        let remembered = remembered.await;
        let complete = match synced {
            Some(status) => status.await.is_ok_and(|status| status.caught_up),
            None => true,
        };
        (venues, remembered, complete, saved_venues.await)
    };
    s.spawn(
        reads,
        move |s, (venues, remembered, complete, saved), tx| {
            me_mut(s).door.restoring_venue = false;
            me_mut(s).saved = saved_venues::SavedVenues::read(saved.ok().flatten().as_deref());
            // Every way in (launch, refresh, sign-in) reaches here, before a venue
            // opens.
            s.emit(Event::SignedIn, tx);
            landed(s, generation, waited, key, venues, remembered, complete, tx);
            door::derive_gate(s);
        },
    );
}

#[allow(clippy::too_many_arguments)]
fn landed(
    s: &mut Luma,
    generation: u64,
    waited: bool,
    key: String,
    venues: Result<Vec<Venue>, LibraryError>,
    remembered: Result<Option<String>, LibraryError>,
    complete: bool,
    tx: &mut Tx,
) {
    let Some(state) = current(s, generation) else {
        return;
    };
    let rows = match venues {
        Ok(rows) => rows,
        Err(error) => return state.fail(error),
    };
    me_mut(s).catalogue = Some(rows.clone());
    let Some(state) = current(s, generation) else {
        return;
    };
    let remembered = match remembered {
        Ok(remembered) => remembered,
        Err(error) => return state.fail(error),
    };
    let restore = remembered
        .as_deref()
        .and_then(|id| rows.iter().find(|venue| venue.id == id))
        .cloned();
    if let Some(venue) = restore {
        close(s);
        return open_venue(s, venue, tx);
    }
    // Nothing to open yet, and the download is still coming: what is missing
    // may only be on its way.
    if !waited && !complete && (rows.is_empty() || remembered.is_some()) {
        close(s);
        return door::restore_venue_once_synced(s);
    }
    if remembered.is_some() && complete {
        let clear = s.library.remove_session_item(&key);
        s.spawn(clear, |_, _, _| {});
    }
    if let Some(state) = current(s, generation) {
        state.finish(rows);
    }
    sync_overlay(s);
}

/// Keeps the venues for the next time the dialog opens.
pub(crate) fn remember(s: &mut Luma, venues: &[Venue]) {
    me_mut(s).catalogue = Some(venues.to_vec());
}

pub(crate) fn show_venues(s: &mut Luma) {
    show_dialog(s, None);
}

pub(crate) fn show_dialog(s: &mut Luma, entry: Option<Entry>) {
    let generation = next_generation(s);
    let mut state = VenuePicker::loading(generation, entry);
    if let Some(venues) = me(s).catalogue.clone() {
        state.finish(venues);
    }
    me_mut(s).picker = Some(state);
    sync_overlay(s);
    let pending = s.library.venues();
    s.spawn(pending, move |s, result, tx| {
        if let Ok(rows) = &result {
            remember(s, rows);
        }
        let Some(state) = current(s, generation) else {
            return;
        };
        match result {
            Ok(rows) if state.loaded && !state.load_failed => state.refresh(rows),
            Ok(rows) => state.finish(rows),
            Err(error) => state.fail(error),
        }
        let sharing = state
            .sharing
            .as_ref()
            .map(|sharing| sharing.venue.id.clone());
        let share_route = state.route() == Route::Share;
        sync_overlay(s);
        if let Some(venue_id) = sharing {
            if share_route {
                share::focus_primary(s, tx);
            }
            share::load_members(s, venue_id);
        }
    });
}

/// Re-read the catalogue in place: rebuilding the picker would throw away
/// the route and whatever was typed, and a sync arriving mid-join would
/// bounce the person back to the list.
pub(crate) fn refresh(s: &mut Luma) {
    let Some(state) = picker(s) else {
        return;
    };
    if !state.loaded || state.load_failed {
        return show_venues(s);
    }
    let generation = state.generation;
    let sharing = state
        .sharing
        .as_ref()
        .filter(|_| state.route() == Route::Share)
        .map(|sharing| sharing.venue.id.clone());
    let pending = s.library.venues();
    s.spawn(pending, move |s, result, _| {
        if let Ok(rows) = &result {
            remember(s, rows);
        }
        if let (Some(state), Ok(rows)) = (current(s, generation), result) {
            state.refresh(rows);
            sync_overlay(s);
        }
    });
    if let Some(venue_id) = sharing {
        share::load_members(s, venue_id);
    }
}

pub(crate) fn opened(s: &mut Luma, venue: &Venue, tx: &mut Tx) {
    if s.library.user_id().is_none() {
        return;
    }
    close(s);
    let me = me_mut(s);
    me.arriving = None;
    me.open = Some(crate::menu::OpenVenue::of(venue));
    let remember = s
        .library
        .set_session_item(&s.account_key(LAST_VENUE), &venue.id);
    s.spawn(remember, |_, result, _| {
        if let Err(error) = result {
            log::warn!("could not remember the open venue: {error}");
        }
    });
    // The page stays: a switch changes the venue, and the areas hearing
    // `OpenVenue` after this read the page being kept from the mode.
    let page = s.workspace.mode();
    if s.venues.focus(Some(venue.id.clone()), &mut s.workspace) {
        s.workspace.set_mode(page);
        s.emit(Event::VenueFocused(Some(venue.id.clone())), tx);
    }
}

pub(crate) fn open_venue(s: &mut Luma, venue: Venue, tx: &mut Tx) {
    s.emit(Event::OpenVenue(venue), tx);
}

fn with_picker(s: &mut Luma, edit: impl FnOnce(&mut VenuePicker)) {
    if let Some(state) = picker_mut(s) {
        edit(state);
    }
}

pub(crate) fn query_changed(s: &mut Luma) {
    with_picker(s, VenuePicker::refilter);
}

pub(crate) fn name_changed(s: &mut Luma) {
    with_picker(s, |state| state.create_failed = false);
}

pub(crate) fn code_changed(s: &mut Luma, tx: &mut Tx) {
    let Some(state) = picker_mut(s) else {
        return;
    };
    state.join_error = None;
    // A whole code needs no Enter: there is nothing left to type.
    if normalize_share_code(state.code.text()).is_some() {
        join(s, tx);
    }
}

pub(crate) fn key(s: &mut Luma, event: &rune::KeyEvent, tx: &mut Tx) -> bool {
    use rune::Key;
    let Some(state) = picker(s) else {
        return false;
    };
    let route = state.route();
    let field_empty = match route {
        Route::Browse => state.search.is_empty(),
        Route::Create => state.name.is_empty(),
        Route::Join => state.code.is_empty(),
        Route::Share => true,
    };
    match (route, &event.key) {
        // A name is edited, so ← only leaves an empty field.
        (Route::Create, Key::Left | Key::Backspace) if field_empty => cancel_create(s, tx),
        // On the create route Enter alone commits: there is no list under the
        // cursor for it to mean anything else.
        (Route::Create, Key::Enter) => create(s, tx),
        // A code is edited, so ← only leaves an empty field.
        (Route::Join, Key::Left | Key::Backspace) if field_empty => cancel_join(s, tx),
        (Route::Join, Key::Enter) => join(s, tx),
        (Route::Share, Key::Left | Key::Backspace) => close_share(s, tx),
        (Route::Browse, Key::Up) => step(s, -1, tx),
        (Route::Browse, Key::Down) => step(s, 1, tx),
        (Route::Browse, Key::Enter | Key::Right) => open_active(s, tx),
        _ => return false,
    }
    true
}

pub(crate) fn chord(s: &mut Luma, chord: Chord, tx: &mut Tx) {
    let Some(route) = picker(s).map(VenuePicker::route) else {
        return;
    };
    match (chord, route) {
        (Chord::Create, Route::Browse) => show_create(s),
        (Chord::Create, Route::Create) => create(s, tx),
        (Chord::Create, Route::Join) => join(s, tx),
        (Chord::Join, Route::Browse | Route::Create) => show_join(s),
        (Chord::Share, Route::Browse) => share::share_active(s, tx),
        (Chord::CopyCode, Route::Share) => share::copy_code(s, tx),
        _ => {}
    }
}

fn step(s: &mut Luma, delta: isize, tx: &mut Tx) {
    with_picker(s, |state| {
        let count = state.shown.len();
        if count == 0 {
            return;
        }
        state.active = (state.active as isize + delta).rem_euclid(count as isize) as usize;
    });
    if let Some(venue) = picker(s).and_then(|state| state.shown.get(state.active)) {
        tx.scroll_into_view(format!("venue-{}", venue.id));
    }
}

fn open_active(s: &mut Luma, tx: &mut Tx) {
    let venue = picker(s).and_then(|state| state.shown.get(state.active).cloned());
    if let Some(venue) = venue {
        open_venue(s, venue, tx);
    }
}

pub(crate) fn open_listed(s: &mut Luma, id: &str, tx: &mut Tx) {
    let venue =
        picker(s).and_then(|state| state.venues.iter().find(|venue| venue.id == id).cloned());
    if let Some(venue) = venue {
        let id = venue.id.clone();
        open_venue(s, venue, tx);
        land_on(s, id, tx);
    }
}

/// The page on screen comes along: a switch changes the venue, not where the
/// person is in it. Rig and Live always have something to show, so a venue
/// seen for the first time opens their body; Arrange lands on the track list,
/// which the library area carries the selected track to.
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

/// The page is not a card, so there is nothing to morph to: the card over it
/// leaves as a closing dialog does.
fn go_root(state: &mut VenuePicker) {
    state.go(Route::Browse);
}

pub(crate) fn show_create(s: &mut Luma) {
    with_picker(s, |state| {
        state.go(Route::Create);
        state.create_failed = false;
    });
    sync_overlay(s);
}

pub(crate) fn cancel_create(s: &mut Luma, tx: &mut Tx) {
    if leave_entry(s, Route::Create, tx) {
        return;
    }
    with_picker(s, |state| {
        if !state.creating {
            go_root(state);
        }
    });
    sync_overlay(s);
}

pub(crate) fn create(s: &mut Luma, _tx: &mut Tx) {
    let Some(state) = picker_mut(s) else {
        return;
    };
    let name = state.name.text().trim().to_string();
    if name.is_empty() || state.creating {
        return;
    }
    state.creating = true;
    state.create_failed = false;
    let generation = state.generation;
    let pending = s.library.create_venue(&name, None);
    s.spawn(pending, move |s, result, tx| {
        created(s, generation, result, tx)
    });
}

/// The welcome page's other way in: a venue with a stage, lights and groups
/// already in it, so there is something to light before anything is built.
pub(crate) fn create_demo(s: &mut Luma) {
    let Some(state) = picker_mut(s) else {
        return;
    };
    if state.creating {
        return;
    }
    state.creating = true;
    state.create_failed = false;
    let generation = state.generation;
    let pending = s.library.create_demo_venue();
    s.spawn(pending, move |s, result, tx| {
        created(s, generation, result, tx)
    });
}

fn created(s: &mut Luma, generation: u64, result: Result<Venue, LibraryError>, tx: &mut Tx) {
    if current(s, generation).is_none() {
        return;
    }
    match result {
        // A venue just made opens on its rig: an empty one to be set up, the
        // demo to be looked at.
        Ok(venue) => {
            open_rig(s, venue, tx);
        }
        Err(error) => {
            log::warn!("could not create a venue: {error}");
            if let Some(state) = picker_mut(s) {
                state.creating = false;
                state.create_failed = true;
            }
        }
    }
}

pub(crate) fn show_join(s: &mut Luma) {
    with_picker(s, |state| {
        if !state.loaded || state.load_failed {
            return;
        }
        state.go(Route::Join);
        state.join_error = None;
    });
    sync_overlay(s);
}

pub(crate) fn cancel_join(s: &mut Luma, tx: &mut Tx) {
    if leave_entry(s, Route::Join, tx) {
        return;
    }
    with_picker(s, |state| {
        if !state.joining {
            go_root(state);
        }
    });
    sync_overlay(s);
}

pub(crate) fn join(s: &mut Luma, _tx: &mut Tx) {
    let Some(state) = picker_mut(s) else {
        return;
    };
    let code = state.code.text().trim().to_string();
    if code.is_empty() || state.joining {
        return;
    }
    state.joining = true;
    state.join_error = None;
    let generation = state.generation;
    let pending = s.library.join_venue(&code);
    s.spawn(pending, move |s, result, _| {
        let Some(state) = current(s, generation) else {
            return;
        };
        match result {
            Ok(venue_id) => await_joined(s, venue_id),
            Err(error) => {
                state.joining = false;
                state.join_error = Some(prose(&error));
            }
        }
    });
}

/// The server took the code: the account is in, and the venue's rows are on
/// their way down. Opening anything else in the meantime ends the wait: the
/// joined venue is in the list when it lands.
fn await_joined(s: &mut Luma, venue_id: String) {
    me_mut(s).arriving = Some(venue_id.clone());
    close(s);
    poll_joined(s, venue_id);
}

fn poll_joined(s: &mut Luma, venue_id: String) {
    if me(s).arriving.as_deref() != Some(venue_id.as_str()) {
        return;
    }
    let pending = s.library.joined_venue(&venue_id);
    s.spawn(pending, move |s, venue, tx| {
        if me(s).arriving.as_deref() != Some(venue_id.as_str()) {
            return;
        }
        match venue.ok().flatten() {
            Some(venue) => open_venue(s, venue, tx),
            None => s.after(Duration::from_millis(250), move |s, _| {
                poll_joined(s, venue_id)
            }),
        }
    });
}

pub(crate) fn close_share(s: &mut Luma, tx: &mut Tx) {
    if leave_entry(s, Route::Share, tx) {
        return;
    }
    with_picker(s, go_root);
    sync_overlay(s);
}

/// When the venue menu sent the picker straight to `route`, the dialog closes
/// rather than stepping back to a list the person never saw.
fn leave_entry(s: &mut Luma, route: Route, _tx: &mut Tx) -> bool {
    let leaving = picker(s).is_some_and(|state| {
        state.entry.as_ref().map(Entry::route) == Some(route) && !state.creating && !state.joining
    });
    if leaving {
        close(s);
    }
    leaving
}

pub(crate) fn display_code(venue: &Venue) -> Option<String> {
    venue.share_code.as_deref().map(display_share_code)
}

pub(super) fn open_rig(s: &mut Luma, venue: Venue, tx: &mut Tx) {
    let target = Target::Venue {
        venue: venue.id.clone(),
    };
    open_venue(s, venue, tx);
    s.emit(
        Event::Open {
            target,
            thread: None,
        },
        tx,
    );
}
