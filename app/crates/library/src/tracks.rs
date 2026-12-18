//! # Filtering is the view's job, not the query's
//!
//! `list_tracks_enriched(venue_id)` returns the *whole visible library* and
//! decorates each row with that venue's clip count; the venue id scopes the
//! decoration, not the result set. The list keeps only the rows with
//! `is_in_venue`, the durable score-existence signal. Clip counts are
//! presentation metadata and never decide membership, so a newly added track
//! is visible before its first annotation is authored.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use luma_core::agent_links::ChatStatus;
use luma_core::keymap::context;
use luma_core::workspace::{Mode, Target};
use luma_core::{Event, LibraryError, Luma};
use luma_lib::models::folders::Folder;
use luma_lib::models::tracks::TrackBrowserRow;
use luma_lib::models::venues::Venue;
use luma_ui::icons::IconName;
use luma_ui::node::{AgentNode as _, Role};
use luma_ui::text_input::Event as FieldEvent;
use luma_ui::{float, fonts, glass, ladder};
use rune::{
    Cursor, Cx, Drag, El, GrowthSpec, Key, KeyEvent, Phase, ScrollSpec, Tx, col, el, row, text,
};

use crate::{library, library_mut};

mod completeness;
pub(crate) mod folders;
pub(crate) mod scores;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Ownership {
    Mine,
    All,
}

impl Ownership {
    const ALL: [Ownership; 2] = [Ownership::All, Ownership::Mine];

    fn label(self) -> &'static str {
        match self {
            Ownership::Mine => "Mine",
            Ownership::All => "All",
        }
    }

    fn admits(self, track: &TrackBrowserRow, user: &str) -> bool {
        match self {
            Ownership::All => true,
            Ownership::Mine => track.uid.as_deref() == Some(user),
        }
    }
}

/// Folders do not nest, so this is the whole of the first column's state and
/// there are always exactly three columns.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) enum Place {
    All,
    Folder(String),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Column {
    Places,
    Tracks,
    Scores,
}

/// The page over the library's tracks (`s.tracks`). [`Self::shown`] is indices
/// into them rather than a second copy, recomputed on every state change
/// instead of on every draw: a draw happens per frame and per hover, and
/// re-filtering a full library there is the difference between a scroll that
/// keeps up and one that does not.
pub(crate) struct Tracks {
    venue_id: String,
    venue_name: String,
    load_generation: u64,
    folders: Rc<[Folder]>,
    place: Place,
    track: Option<String>,
    shown: Rc<[usize]>,
    counts: Rc<[usize]>,
    all_count: usize,
    pub(crate) scores: Option<scores::Scores>,
    column: Column,
    /// One slot: two menus open at once is the bug it rules out.
    menu: Option<folders::Menu>,
    rename: Option<folders::Rename>,
    /// Written as the tracks land, with [`Self::load_failed`], so "still
    /// loading" and "nothing to show" can never be confused for one another.
    loaded: bool,
    load_failed: bool,
    ownership: Ownership,
    query: String,
    user: String,
    /// A score chosen from another venue's list, as (track, score), to open
    /// here once this venue's catalogue has landed.
    pub(crate) arrival: Option<(String, String)>,
    landing: Option<String>,
    /// Bumped whenever [`Self::shown`] changes, so the virtual list rekeys.
    version: u64,
    /// The completeness gauge whose card is up: the pointer has rested on it.
    hover: Option<completeness::Gauge>,
    /// Each track's scores as last read, so choosing a track lists them at once
    /// while they are read again. Holds at most the venue's tracks.
    pub(crate) listings: HashMap<String, Rc<[scores::ScoreRow]>>,
    /// A read of [`Self::listings`] ahead of need is under way.
    reading_ahead: bool,
}

impl Tracks {
    fn new(venue: &Venue, user: String, generation: u64) -> Self {
        Self {
            venue_id: venue.id.clone(),
            venue_name: venue.name.clone(),
            load_generation: generation,
            folders: Rc::from(Vec::new()),
            place: Place::All,
            track: None,
            shown: Rc::from(Vec::new()),
            counts: Rc::from(Vec::new()),
            all_count: 0,
            scores: None,
            column: Column::Places,
            menu: None,
            rename: None,
            loaded: false,
            load_failed: false,
            ownership: Ownership::All,
            query: String::new(),
            user,
            arrival: None,
            landing: None,
            version: 0,
            hover: None,
            listings: HashMap::new(),
            reading_ahead: false,
        }
    }

    pub(crate) fn venue_id(&self) -> &str {
        &self.venue_id
    }

    pub(crate) fn venue_name(&self) -> &str {
        &self.venue_name
    }

    pub(crate) fn user(&self) -> &str {
        &self.user
    }

    pub(crate) fn load_generation(&self) -> u64 {
        self.load_generation
    }

    fn searching(&self) -> bool {
        !self.query.trim().is_empty()
    }

    fn shown_place(&self) -> &Place {
        const ALL: &Place = &Place::All;
        if self.searching() { ALL } else { &self.place }
    }

    fn filter(&self, rows: &[TrackBrowserRow]) -> Vec<usize> {
        let query = self.query.trim().to_lowercase();
        rows.iter()
            .enumerate()
            .filter(|(_, row)| {
                row.is_in_venue && self.ownership.admits(row, &self.user) && matches(row, &query)
            })
            .map(|(index, _)| index)
            .collect()
    }

    /// The path never runs through something that is not on screen.
    fn refilter(&mut self, rows: &[TrackBrowserRow]) {
        if let Place::Folder(id) = &self.place
            && self.loaded
            && !self.folders.iter().any(|folder| folder.id == *id)
        {
            self.place = Place::All;
        }
        let admitted = self.filter(rows);
        fn held(folder: &Folder) -> HashSet<&str> {
            folder.track_ids.iter().map(String::as_str).collect()
        }
        self.counts = self
            .folders
            .iter()
            .map(|folder| {
                let held = held(folder);
                admitted
                    .iter()
                    .filter(|row| held.contains(rows[**row].id.as_str()))
                    .count()
            })
            .collect();
        self.all_count = admitted.len();
        let place = match self.shown_place() {
            Place::All => None,
            Place::Folder(id) => self.folders.iter().find(|folder| folder.id == *id),
        };
        self.shown = match place {
            None => admitted.into(),
            Some(folder) => {
                let held = held(folder);
                admitted
                    .into_iter()
                    .filter(|row| held.contains(rows[*row].id.as_str()))
                    .collect()
            }
        };
        self.version = self.version.wrapping_add(1);
        if self.track.is_some() && self.selected_track(rows).is_none() {
            self.track = None;
            self.scores = None;
            if self.column == Column::Scores {
                self.column = Column::Tracks;
            }
        }
    }

    fn selected_track(&self, rows: &[TrackBrowserRow]) -> Option<usize> {
        let track = self.track.as_deref()?;
        self.shown.iter().position(|row| rows[*row].id == track)
    }

    fn places(&self) -> Vec<Place> {
        std::iter::once(Place::All)
            .chain(
                self.folders
                    .iter()
                    .map(|folder| Place::Folder(folder.id.clone())),
            )
            .collect()
    }

    fn path_state(&self, column: Column, on_path: bool) -> Lit {
        match (on_path, self.column == column) {
            (false, _) => Lit::Rest,
            (true, true) => Lit::Focused,
            (true, false) => Lit::Path,
        }
    }

    fn listed(&self, rows: &[TrackBrowserRow], track_id: &str) -> bool {
        self.shown.iter().any(|row| rows[*row].id == track_id)
    }
}

/// `query` is already lowercased and trimmed.
pub(crate) fn matches(track: &TrackBrowserRow, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    [&track.title, &track.artist, &track.album]
        .into_iter()
        .flatten()
        .any(|field| field.to_lowercase().contains(query))
}

pub(crate) fn page(s: &Luma) -> Option<&Tracks> {
    library(s).tracks.as_ref()
}

pub(crate) fn page_mut(s: &mut Luma) -> Option<&mut Tracks> {
    library_mut(s).tracks.as_mut()
}

pub(crate) fn open_venue(s: &mut Luma, venue: Venue, tx: &mut Tx) {
    // While nobody is signed in, the sign-in screen is the whole app and
    // nothing opens behind it.
    let Some(user) = s.library.user_id() else {
        return;
    };
    // Onboarding has already put the arriving venue's modes on screen and
    // restores the page only after this event, so the mode that decides is
    // the one the left venue was parked in.
    let left_modes = page(s).and_then(|left| {
        s.venues
            .sets(&s.workspace)
            .find(|(venue, _)| *venue == left.venue_id)
            .map(|(_, modes)| modes)
    });
    let landing = match (page(s), left_modes) {
        (Some(left), Some(modes)) if modes.mode() == Mode::Arrange => {
            match modes.of_mode(Mode::Arrange) {
                Some(slot) => match &slot.target {
                    Target::Score { track, .. } => Some(track.clone()),
                    _ => None,
                },
                None => left.track.clone(),
            }
        }
        _ => None,
    };
    crate::add_tracks::close(s, tx);
    let me = library_mut(s);
    me.venue_generation = me.venue_generation.wrapping_add(1);
    let generation = me.venue_generation;
    me.search.set_text("");
    let mut tracks = Tracks::new(&venue, user, generation);
    tracks.landing = landing.clone();
    me.tracks = Some(tracks);
    let venue_id = venue.id.clone();
    if landing.is_some() {
        // The list comes to the front, the venue's tabs open behind it.
        s.workspace.show_tracks();
        s.workspace.set_mode(Mode::Arrange);
    }
    let pending = s.library.tracks(&venue_id);
    s.spawn(pending, move |s, result, tx| {
        tracks_landed(s, &venue_id, generation, result, tx);
        let Some(state) = page_mut(s)
            .filter(|tracks| tracks.venue_id == venue_id && tracks.load_generation == generation)
        else {
            return;
        };
        let arrival = state.arrival.take();
        let landing = state.landing.take();
        let tracks: Vec<String> = venue_tracks(s).map(|row| row.id.clone()).collect();
        s.emit(
            Event::CatalogueLoaded {
                venue: venue_id.clone(),
                tracks,
                restore_score: arrival.is_none() && landing.is_none(),
            },
            tx,
        );
        if let Some((track, score)) = arrival {
            scores::open_score(s, &venue_id, &track, &score, tx);
        }
        let here = landing.filter(|track| s.tracks.get(track).is_some_and(|row| row.is_in_venue));
        if let Some(track) = here {
            show_track(s, &track, tx);
        }
    });
}

/// The open venue's tracks: the library's, less those it does not have. None
/// until its own read has landed, as until then the tracks say which the last
/// venue had.
pub(crate) fn venue_tracks(s: &Luma) -> impl Iterator<Item = &TrackBrowserRow> {
    let loaded = page(s).is_some_and(|state| state.loaded);
    s.tracks
        .rows()
        .iter()
        .filter(move |row| loaded && row.is_in_venue)
}

fn show_ownership(s: &mut Luma, ownership: Ownership) {
    let rows = s.tracks.rows().clone();
    if let Some(state) = page_mut(s) {
        state.ownership = ownership;
        state.refilter(&rows);
    }
}

/// Filtering is immediate, with no debounce: the work is one pass over a
/// `Vec` and a virtualized list that redraws a screenful either way.
fn track_search_changed(s: &mut Luma) {
    let query = library(s).search.text().to_string();
    let rows = s.tracks.rows().clone();
    if let Some(state) = page_mut(s) {
        state.query = query;
        state.refilter(&rows);
    }
}

/// Escape inside the search field clears a query rather than reaching the
/// shell: a query is the nearest thing to dismiss when one is up.
fn track_search_escape(s: &mut Luma) -> bool {
    if library(s).search.is_empty() {
        return false;
    }
    library_mut(s).search.set_text("");
    track_search_changed(s);
    true
}

/// A read of the library's tracks landing for this page, unless the page has
/// moved to another venue since it was asked for: the only writer of
/// `s.tracks`, so the page re-filters as they change.
pub(crate) fn tracks_landed(
    s: &mut Luma,
    venue_id: &str,
    generation: u64,
    result: Result<Vec<TrackBrowserRow>, LibraryError>,
    tx: &mut Tx,
) {
    let Some(state) = page_mut(s)
        .filter(|state| state.venue_id == venue_id && state.load_generation == generation)
    else {
        return;
    };
    let rows: Rc<[TrackBrowserRow]> = match result {
        Ok(rows) => rows.into(),
        Err(error) => {
            log::warn!("Could not load the tracks: {error}");
            state.load_failed = true;
            return;
        }
    };
    state.loaded = true;
    state.load_failed = false;
    state.refilter(&rows);
    s.tracks.replace(rows.clone());
    scores::read_ahead(s);
    // Which tracks a folder holds is a question about the same rows, so the
    // folders are re-read with them.
    folders::reload_folders(s);
    // A loaded catalogue is the only statement this shell ever gets about
    // which tracks exist: there is no delete gesture, so a track that has
    // stopped appearing here has gone, and a score remembered under it can
    // never be reached again.
    s.close_where(
        |target| match target {
            Target::Score { venue, track, .. } if venue == venue_id => {
                rows.iter().any(|row| row.id == *track)
            }
            _ => true,
        },
        tx,
    );
}

pub(crate) fn front_track(s: &Luma) -> Option<&str> {
    match &s.workspace.of_mode(Mode::Arrange)?.target {
        Target::Score { track, .. } => Some(track),
        _ => None,
    }
}

/// Another place opens with nothing
/// selected in it, as a folder does in Finder. A search lists every place's
/// tracks, so choosing a place ends it.
pub(crate) fn select_place(s: &mut Luma, place: Place) {
    let rows = s.tracks.rows().clone();
    let me = library_mut(s);
    let Some(state) = me.tracks.as_mut() else {
        return;
    };
    state.menu = None;
    if *state.shown_place() != place {
        state.track = None;
        state.scores = None;
    }
    state.place = place;
    state.column = Column::Places;
    if state.searching() {
        state.query.clear();
        me.search.set_text("");
    }
    if let Some(state) = me.tracks.as_mut() {
        state.refilter(&rows);
    }
}

pub(crate) fn open_track_list(s: &mut Luma, tx: &mut Tx) -> bool {
    if page(s).is_none() {
        return false;
    }
    match front_track(s).map(str::to_string) {
        Some(track) => reveal_track(s, &track, tx),
        None => {
            s.workspace.set_mode(Mode::Arrange);
            scores::reload_venue_tracks(s);
        }
    }
    true
}

/// A browser's new tab: the track list, in its own tab.
pub(crate) fn new_tab(s: &mut Luma) -> bool {
    if page(s).is_none() {
        return false;
    }
    s.workspace.show_tracks();
    s.workspace.set_mode(Mode::Arrange);
    scores::reload_venue_tracks(s);
    true
}

pub(crate) fn reveal_track(s: &mut Luma, track_id: &str, tx: &mut Tx) {
    if page(s).is_none() {
        return;
    }
    s.workspace.show_tracks();
    s.workspace.set_mode(Mode::Arrange);
    show_track(s, track_id, tx);
    // Selecting a track lists its scores only when it was not selected
    // already, and the track coming back from Arrange usually was.
    scores::refresh_score_listing(s);
}

fn show_track(s: &mut Luma, track_id: &str, tx: &mut Tx) {
    let rows = s.tracks.rows().clone();
    if page(s).is_some_and(|state| !state.listed(&rows, track_id)) {
        select_place(s, Place::All);
    }
    if let Some(state) = page_mut(s).filter(|state| !state.listed(&rows, track_id)) {
        state.ownership = Ownership::All;
        state.refilter(&rows);
    }
    select_track(s, track_id, tx);
}

/// Selects a track the keyboard or a reveal moved to, scrolling the list just
/// far enough to show it.
pub(crate) fn select_track(s: &mut Luma, track_id: &str, tx: &mut Tx) {
    if page(s).is_some_and(|state| state.listed(s.tracks.rows(), track_id)) {
        tx.scroll_into_view(track_key(track_id));
    }
    pick_track(s, track_id);
}

/// Selects a track where it is: a pressed row is already in view.
fn pick_track(s: &mut Luma, track_id: &str) {
    let rows = s.tracks.rows().clone();
    let Some(state) = page_mut(s) else {
        return;
    };
    state.menu = None;
    state.column = Column::Tracks;
    if state.track.as_deref() == Some(track_id) && state.scores.is_some() {
        if let Some(scores) = &mut state.scores {
            scores.cursor = None;
        }
        return;
    }
    // By id rather than by place in the list: a press was registered against
    // a *filtered* list, and the filters can change before it lands.
    let Some(track) = rows.iter().find(|row| row.id == track_id).cloned() else {
        return;
    };
    state.track = Some(track_id.to_string());
    let listed = state.listings.get(track_id).cloned();
    state.scores = Some(scores::Scores::new(track, listed));
    scores::load_track_scores(s, track_id);
}

fn track_list_key(s: &mut Luma, key: &Key, tx: &mut Tx) -> bool {
    let Some(state) = page(s) else {
        return false;
    };
    let step: isize = match key {
        Key::Up => -1,
        Key::Down => 1,
        _ => 0,
    };
    let vertical = matches!(key, Key::Up | Key::Down);
    match (state.column, key) {
        (Column::Places, _) if vertical => {
            let places = state.places();
            let at = places
                .iter()
                .position(|place| place == state.shown_place())
                .unwrap_or(0);
            let next = (at as isize + step).clamp(0, places.len() as isize - 1) as usize;
            select_place(s, places[next].clone());
        }
        (Column::Places, Key::Right | Key::Enter) => {
            let first = state
                .shown
                .first()
                .map(|row| s.tracks.rows()[*row].id.clone());
            if let Some(track) = state.track.clone().or(first) {
                select_track(s, &track, tx);
            }
        }
        (Column::Tracks, _) if vertical => {
            if state.shown.is_empty() {
                return true;
            }
            let next = match state.selected_track(s.tracks.rows()) {
                None => 0,
                Some(at) => (at as isize + step).clamp(0, state.shown.len() as isize - 1) as usize,
            };
            let track = s.tracks.rows()[state.shown[next]].id.clone();
            select_track(s, &track, tx);
        }
        (Column::Tracks, Key::Left) => {
            if let Some(state) = page_mut(s) {
                state.track = None;
                state.scores = None;
                state.column = Column::Places;
            }
        }
        (Column::Tracks, Key::Right | Key::Enter) => {
            if let Some(state) = page_mut(s) {
                let venue = state.venue_id.clone();
                if let Some(scores) = state.scores.as_mut().filter(|scores| scores.loaded)
                    && !scores.items(&venue).is_empty()
                {
                    scores.cursor = Some(scores.cursor.unwrap_or(0));
                    state.column = Column::Scores;
                }
            }
        }
        (Column::Scores, _) if vertical => {
            if let Some(state) = page_mut(s) {
                let venue = state.venue_id.clone();
                if let Some(scores) = &mut state.scores {
                    let last = scores.items(&venue).len().saturating_sub(1) as isize;
                    let at = scores.cursor.map_or(-1, |at| at as isize);
                    scores.cursor = Some((at + step).clamp(0, last) as usize);
                }
            }
        }
        (Column::Scores, Key::Left) => {
            if let Some(state) = page_mut(s) {
                if let Some(scores) = &mut state.scores {
                    scores.cursor = None;
                }
                state.column = Column::Tracks;
            }
        }
        (Column::Scores, Key::Enter) => {
            let venue = state.venue_id.clone();
            let chosen = state.scores.as_ref().and_then(|scores| {
                let item = *scores.items(&venue).get(scores.cursor?)?;
                Some((scores.track.id.clone(), item))
            });
            if let Some((track, item)) = chosen {
                scores::choose_score_item(s, &track, item, tx);
            }
        }
        (Column::Scores, Key::Right) => {}
        _ => return false,
    }
    true
}

/// Give the keyboard to the columns: a press on a row there is a press in a
/// keyboard-driven view, and the arrows should answer it next.
pub(crate) fn focus_columns(tx: &mut Tx) {
    tx.focus(context::TRACKS, false);
}

fn search_to_tracks(s: &mut Luma, tx: &mut Tx) {
    let Some(first) = page(s).and_then(|state| {
        state
            .shown
            .first()
            .map(|row| s.tracks.rows()[*row].id.clone())
    }) else {
        return;
    };
    focus_columns(tx);
    select_track(s, &first, tx);
}

const PAD_X: f32 = 16.;
const GAP: f32 = 12.;
const HEAD_HEIGHT: f32 = 52.;
/// Every row in every column, places, tracks and scores alike: one height, so
/// a row in one column lines up with its neighbours in the next.
pub(crate) const ROW: f32 = 36.;
pub(crate) const ROW_INSET: f32 = 12.;
const DOT: f32 = 6.;
const SEARCH_WIDTH: f32 = 260.;
pub(crate) const DEFAULT_WIDTHS: [f32; 2] = [200., 340.];
const COLUMN_MIN: f32 = 140.;
const SCORES_MIN: f32 = 260.;
const HAIRLINE: f32 = 1.;
const GRIP: f32 = 7.;
pub(crate) const HEADER_TEXT: f32 = 13.;
pub(crate) const PLACEHOLDER: &str = "Search tracks";
const COLUMNS_KEY: &str = "library/columns";

pub fn view(s: &Luma, cx: &mut Cx<Luma>) -> El {
    let Some(state) = page(s) else {
        return col().key(context::TRACKS).grow(1.0);
    };
    let body = if state.load_failed {
        luma_ui::plate("Could not load the tracks", ladder::muted_foreground())
    } else if !state.loaded {
        luma_ui::plate("Loading tracks…", ladder::muted_foreground())
    } else {
        columns(s, state, cx)
    };
    if let Some(menu) = folders::menu(state) {
        float::mount(menu);
    }
    if let Some(menu) = scores::menu(state) {
        float::mount(menu);
    }
    if let Some(card) = completeness::card(s, state) {
        float::mount(card);
    }
    col()
        .key(context::TRACKS)
        .focusable(true)
        .w_full()
        .h_full()
        .min_h(0.0)
        .on_key(|s: &mut Luma, event: &KeyEvent, tx| {
            if tx.focused() != Some(context::TRACKS)
                || event.mods.cmd
                || event.mods.alt
                || event.mods.ctrl
                || event.mods.shift
            {
                return false;
            }
            track_list_key(s, &event.key, tx)
        })
        .child(header(s, state))
        .child(body)
        .agent_node(Role::Card, "Track list")
}

fn words(content: impl Into<String>, size: f32, color: rune::Color) -> El {
    text(content)
        .font(fonts::sans(size, fonts::REGULAR))
        .color(color)
}

fn header(s: &Luma, state: &Tracks) -> El {
    let count = venue_tracks(s).count();
    row()
        .h(HEAD_HEIGHT)
        .w_full()
        .items_center()
        .gap(GAP)
        .px(PAD_X)
        .border_sides([0.0, 0.0, 1.0, 0.0], glass::panel_seam())
        .child(
            text("Tracks")
                .font(fonts::sans(15., fonts::SEMIBOLD))
                .color(glass::ink(0.95)),
        )
        .child(words(
            format!("{count} in {}", state.venue_name),
            12.,
            glass::ink(glass::TEXT_TERTIARY),
        ))
        .child(el().grow(1.0))
        .child(search(s))
        .child(ownership_filter(state))
        .child(
            luma_ui::button("Add tracks", luma_ui::Enabled::Yes)
                .key("library/add-track")
                .on_press_tx(|s: &mut Luma, tx| crate::add_tracks::show_add_tracks(s, tx))
                .agent_node(Role::Button, "Add track")
                .el(),
        )
}

fn search(s: &Luma) -> El {
    let field = &library(s).search;
    let value = if field.is_empty() {
        PLACEHOLDER
    } else {
        field.text()
    };
    float::field()
        .key("library/search-box")
        .w(SEARCH_WIDTH)
        .h(28.)
        .items_center()
        .gap(6.)
        .child(
            IconName::Search
                .el(14.)
                .color(glass::ink(glass::TEXT_TERTIARY)),
        )
        .child(
            el().grow(1.0).min_w(0.0).child(
                field
                    .view(|s: &mut Luma| &mut library_mut(s).search)
                    .key("library/search")
                    .on_key(|s: &mut Luma, event: &KeyEvent, tx| match event.key {
                        Key::Escape => track_search_escape(s),
                        Key::Down => {
                            search_to_tracks(s, tx);
                            true
                        }
                        _ => false,
                    })
                    .on_event(|s: &mut Luma, event, _tx| {
                        if event == FieldEvent::Edited {
                            track_search_changed(s);
                        }
                    })
                    .build(),
            ),
        )
        // The semantic label is the field's VALUE once there is one: a driver
        // asserting on this is asking what it says, not what it would say if
        // empty.
        .agent_node(Role::Input, value.to_string())
        .agent_focused(field.is_focused())
}

fn ownership_filter(state: &Tracks) -> El {
    float::segmented().children(Ownership::ALL.into_iter().map(|ownership| {
        float::segment(
            ownership.label(),
            ownership == state.ownership,
            format!("library/ownership-{}", ownership.label()),
        )
        .on_press(move |s: &mut Luma| show_ownership(s, ownership))
        .agent_node(Role::Toggle, ownership.label())
    }))
}

fn columns(s: &Luma, state: &Tracks, cx: &mut Cx<Luma>) -> El {
    let [places, tracks_width] = library(s).widths;
    let room = cx.layout_size(COLUMNS_KEY).map_or(0.0, |[w, _]| w);
    let column = |width: f32| col().w(width).h_full().min_h(0.0);
    let rule = || el().w(HAIRLINE).h_full().fill(glass::panel_seam());
    row()
        .key(COLUMNS_KEY)
        .grow(1.0)
        .min_h(0.0)
        .w_full()
        .child(column(places).child(folders::column(s, state)))
        .child(rule())
        .child(column(tracks_width).child(tracks_column(s, state)))
        .child(rule())
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .h_full()
                .child(scores::column(s, state)),
        )
        .child(
            seam(0, places + HAIRLINE / 2., room).agent_node(Role::Slider, "Folders column width"),
        )
        .child(
            seam(1, places + HAIRLINE + tracks_width + HAIRLINE / 2., room)
                .agent_node(Role::Slider, "Tracks column width"),
        )
}

/// `at` is the seam's centre from the page's left edge and `room` the
/// columns' whole width.
fn seam(column: usize, at: f32, room: f32) -> El {
    luma_ui::instant_paint(el())
        .key(format!("library/seam-{column}"))
        .absolute(at - GRIP / 2., 0.0)
        .w(GRIP)
        .h_full()
        .cursor(Cursor::ResizeColumn)
        .hover_fill(glass::glass_hover())
        .on_double_press(move |s: &mut Luma| library_mut(s).widths[column] = DEFAULT_WIDTHS[column])
        .on_drag(move |s: &mut Luma, drag: &mut Drag, _tx| {
            let widths = &mut library_mut(s).widths;
            if drag.phase == Phase::Down {
                drag.data = widths[column];
                return;
            }
            let others: f32 = widths.iter().sum::<f32>() - widths[column];
            let ceiling = (room - others - 2. * HAIRLINE - SCORES_MIN).max(COLUMN_MIN);
            widths[column] = (drag.data + drag.dx).clamp(COLUMN_MIN, ceiling).round();
        })
}

pub(crate) fn track_key(track_id: &str) -> String {
    format!("library/track/{track_id}")
}

/// The second column: the tracks in the selected place, virtualised so a
/// library of thousands costs one screenful.
fn tracks_column(s: &Luma, state: &Tracks) -> El {
    if state.shown.is_empty() {
        let empty = if s.tracks.rows().is_empty() {
            "No tracks imported"
        } else if state.searching() {
            "No matching tracks"
        } else if matches!(state.place, Place::Folder(_)) {
            "No tracks in this folder"
        } else {
            "No matching tracks"
        };
        return float::empty_row(empty).agent_node(Role::Text, empty);
    }
    col()
        .key("library/tracks-scroll")
        .w_full()
        .h_full()
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .child(
            col()
                .key("library/tracks")
                .w_full()
                .growth(GrowthSpec::default())
                .virtual_rows(
                    state.shown.len(),
                    ROW,
                    |s: &Luma, index| {
                        Cow::Owned(page(s).map_or_else(String::new, |state| {
                            track_key(&s.tracks.rows()[state.shown[index]].id)
                        }))
                    },
                    |s: &Luma, index| match page(s) {
                        Some(state) if index < state.shown.len() => track_row(s, state, index),
                        _ => el(),
                    },
                )
                .virtual_rows_version(state.version),
        )
}

fn track_status(s: &Luma, venue: &str, track_id: &str) -> Option<ChatStatus> {
    s.agent
        .statuses
        .iter()
        .filter_map(|(target, status)| match target {
            Target::Score {
                venue: v, track, ..
            } if v == venue && track == track_id => Some(*status),
            _ => None,
        })
        .reduce(ChatStatus::max)
}

fn track_row(s: &Luma, state: &Tracks, index: usize) -> El {
    let track = &s.tracks.rows()[state.shown[index]];
    let chosen = state.track.as_deref() == Some(track.id.as_str());
    let lit = if chosen {
        state.path_state(Column::Tracks, true)
    } else {
        Lit::Rest
    };
    let open = front_track(s) == Some(track.id.as_str());
    let status = track_status(s, &state.venue_id, &track.id);
    let name = luma_core::tracks::name(track);
    let artist = track
        .artist
        .clone()
        .unwrap_or_else(|| "Unknown artist".into());
    let subtitle = sub_line(&artist, track.bpm);
    let length_text = track.duration_seconds.map_or_else(String::new, length);
    let (pressed, menu_track) = (track.id.clone(), track.id.clone());
    column_row(lit, index, track_key(&track.id))
        .pr(ROW_INSET)
        .on_press_tx(move |s: &mut Luma, tx| {
            focus_columns(tx);
            pick_track(s, &pressed);
        })
        .on_secondary_press(move |s: &mut Luma, at, _tx| {
            folders::open_track_menu(
                s,
                folders::Menu::Track {
                    at: (at.x, at.y),
                    track_id: menu_track.clone(),
                },
            );
        })
        .child(s.tracks.cover(track.album_art_path.as_deref(), ROW, false))
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .shrink()
                .child(
                    text(name.clone())
                        .font(fonts::sans(12.5, fonts::REGULAR).lh(16.))
                        .color(glass::ink(0.95))
                        .truncate(),
                )
                .child(
                    text(subtitle.clone())
                        .font(fonts::sans(10.5, fonts::REGULAR).lh(14.))
                        .color(glass::ink(glass::TEXT_SECONDARY))
                        .truncate()
                        .agent_node(Role::Text, subtitle),
                ),
        )
        .children(status.map(|status| status_dot(status, &name)))
        .child(
            col()
                .items_end()
                .child(
                    text(length_text)
                        .font(fonts::mono(11., fonts::REGULAR).lh(16.))
                        .color(glass::ink(if open { 0.95 } else { glass::TEXT_SECONDARY })),
                )
                .child(score_count(track)),
        )
        .child(completeness::gauge(
            completeness::Gauge::Track(track.id.clone()),
            track.venue_completeness,
            &name,
        ))
        .agent_node(Role::Row, name)
}

pub(crate) fn status_dot(status: ChatStatus, subject: &str) -> El {
    let (color, word) = match status {
        ChatStatus::Working => (ladder::status_warn(), "working"),
        ChatStatus::Finished => (ladder::status_ok(), "finished"),
    };
    el().size(DOT, DOT)
        .radius(DOT / 2.)
        .fill(color)
        .agent_node(Role::Text, format!("{subject} {word}"))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Lit {
    Rest,
    Path,
    Focused,
}

/// `index` is the row's place in its run — the column's rows from its top or
/// from the heading above them — and every second one is striped, Finder's
/// way, with a fill under hover's.
pub(crate) fn column_row(lit: Lit, index: usize, key: impl Into<String>) -> El {
    let el = luma_ui::instant_paint(row())
        .key(key)
        .w_full()
        .h(ROW)
        .items_center()
        .gap(10.)
        .cursor(Cursor::Pointer);
    match lit {
        Lit::Focused => el.fill(glass::wash(glass::WASH_EMPHASIS)),
        Lit::Path => el.fill(glass::wash(glass::WASH_PRESSED)),
        Lit::Rest => luma_ui::motion::fade_hover(el.fill(if index % 2 == 1 {
            glass::wash(glass::WASH_STRIPE)
        } else {
            glass::wash(0.)
        }))
        .hover_fill(glass::wash(glass::WASH_SUBTLE)),
    }
}

fn sub_line(artist: &str, bpm: Option<f64>) -> String {
    match bpm {
        Some(bpm) if bpm.fract().abs() < 0.05 => format!("{artist} · {bpm:.0} BPM"),
        Some(bpm) => format!("{artist} · {bpm:.1} BPM"),
        None => artist.to_string(),
    }
}

fn length(seconds: f64) -> String {
    let total = seconds.max(0.).round() as u64;
    format!("{}:{:02}", total / 60, total % 60)
}

/// This is the only place the count is spelled —
/// the automation label is this element's, so a script and a pair of eyes
/// cannot be told different numbers.
fn score_count(track: &TrackBrowserRow) -> El {
    let count = track.venue_score_count;
    let words_ = match count {
        n if n <= 0 => "No scores".to_string(),
        1 => "1 score".to_string(),
        n => format!("{n} scores"),
    };
    text(words_)
        .font(fonts::sans(10.5, fonts::REGULAR).lh(14.))
        .color(glass::ink(glass::TEXT_TERTIARY))
        // Track-scoped, because a script finds nodes across the whole tree
        // and a bare count would match every row at once.
        .agent_node(
            Role::Text,
            format!(
                "{} venue scores: {}",
                luma_core::tracks::name(track),
                count.max(0)
            ),
        )
}

pub(crate) fn folder_statuses(s: &Luma, state: &Tracks) -> Vec<Option<ChatStatus>> {
    let statuses: &HashMap<Target, ChatStatus> = &s.agent.statuses;
    state
        .folders
        .iter()
        .map(|folder| {
            statuses
                .iter()
                .filter_map(|(target, status)| match target {
                    Target::Score { venue, track, .. }
                        if *venue == state.venue_id && folder.track_ids.contains(track) =>
                    {
                        Some(*status)
                    }
                    _ => None,
                })
                .reduce(ChatStatus::max)
        })
        .collect()
}
