//! # One palette, five routes
//!
//! Every route here is the same object — a header band carrying the filter and
//! the submit chip, a list, and a footer legend — and switching route changes
//! only what is *in* it. That is why all routes share [`PALETTE_SIZE`]: a
//! picker that resized as you moved through it would read as three dialogs
//! taking turns, and the morph would spend its whole span animating the frame
//! instead of the content.
//!
//! The body is never given a height. It takes what the card has left after the
//! two bands, which makes "the body does not resize when the list goes sparse,
//! empty, or back to loading" true by construction.

use std::collections::HashSet;
use std::rc::Rc;

use luma_core::keymap::context;
use luma_core::library::{SourceLibrary, SourcePlaylist, SourceTrack, TrackSource};
use luma_core::shell::{AreaOverlay, Overlay};
use luma_core::{LibraryError, Luma};
use luma_lib::error::CommandError;
use luma_lib::models::perform::PerformSource;
use luma_lib::models::tracks::TrackBrowserRow;
use luma_ui::dialog::morph::{self, MorphDialog, MorphSize, RouteDescriptor};
use luma_ui::node::AgentNode as _;
use luma_ui::text_input::TextInput;
use rune::{Cx, El, Tx};

use crate::{library, library_mut};

mod art;
mod browser;
mod deck_sources;
mod import;
mod navigation;
mod palette;
mod preview;
mod progress;
mod rows;
mod source;

pub(crate) use art::ArtCache;
pub(crate) use deck_sources::{connect_source, show_source_dialog};
pub(crate) use import::TrackImportActivity;
pub(crate) use navigation::{chord, show_add_tracks, show_track_import, show_track_to_play};
pub(crate) use preview::{SourcePreview, stop_source_preview};
pub use progress::import_status;

/// 680 wide is comet's
/// palette grammar; the height is the two bands plus a body deep enough for
/// eight rows, so a filtered list rarely needs the scrollbar to make sense.
const PALETTE_SIZE: MorphSize = MorphSize::new(680.0, 416.0);

/// Sized to leave the row's padding either side of
/// it rather than to a round number.
const ART_SIZE: f32 = 32.0;

const SUBMIT_KEY: &str = "library/add-tracks-submit";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Route {
    TrackBrowser,
    SourceLibrary,
    /// Where the dialog goes the moment an import starts, so "Import" visibly does something.
    Progress,
    Sources,
    Connect(deck_sources::SourceKind),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ImportChoice {
    EngineDj,
    Rekordbox,
    Files,
    Folder,
}

impl ImportChoice {
    const ALL: [Self; 4] = [Self::EngineDj, Self::Rekordbox, Self::Files, Self::Folder];

    fn label(self) -> &'static str {
        match self {
            Self::EngineDj => "Engine DJ",
            Self::Rekordbox => "Rekordbox",
            Self::Files => "Files…",
            Self::Folder => "Folder…",
        }
    }

    fn description(self) -> &'static str {
        match self {
            Self::EngineDj => "Playlists from an Engine DJ database",
            Self::Rekordbox => "Playlists and crates from Rekordbox",
            Self::Files => "Audio files from this computer",
            Self::Folder => "Every audio file in a folder",
        }
    }

    fn id(self) -> &'static str {
        match self {
            Self::EngineDj => "library/add-tracks-engine",
            Self::Rekordbox => "library/add-tracks-rekordbox",
            Self::Files => "library/add-tracks-files",
            Self::Folder => "library/add-tracks-folder",
        }
    }
}

/// Why a DJ library's tracks are not listed.
#[derive(Clone, Debug, PartialEq, Eq)]
enum SourceFailure {
    /// There is no library where Luma looked; the words say where that was.
    Missing(String),
    Unreadable,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum SourceRowScope {
    All,
    Playlist(String),
    Search(String),
}

impl Route {
    fn descriptor(self, child: bool) -> RouteDescriptor<Self> {
        RouteDescriptor::exact(self, PALETTE_SIZE.width, PALETTE_SIZE.height)
            .with_transition(morph::direction(child))
    }

    fn parent(self) -> Option<Self> {
        match self {
            Self::TrackBrowser | Self::Sources => None,
            Self::SourceLibrary | Self::Progress => Some(Self::TrackBrowser),
            Self::Connect(_) => Some(Self::Sources),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum SortKey {
    /// The source's own order: a playlist as the DJ arranged it.
    #[default]
    Order,
    Title,
    Artist,
    Bpm,
    Length,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct SourceSort {
    key: SortKey,
    descending: bool,
}

impl SourceSort {
    fn choose(self, key: SortKey) -> Self {
        Self {
            key,
            descending: self.key == key && !self.descending,
        }
    }

    /// Stable, so ties keep the source's order,
    /// and a missing value sorts last whichever way the column runs.
    fn order(self, rows: &[SourceTrack]) -> Vec<usize> {
        use std::cmp::Ordering;
        fn text(value: &Option<String>) -> Option<String> {
            value
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_lowercase)
        }
        fn missing_last<T>(
            a: Option<T>,
            b: Option<T>,
            cmp: impl Fn(T, T) -> Ordering,
            descending: bool,
        ) -> Ordering {
            match (a, b) {
                (Some(a), Some(b)) if descending => cmp(b, a),
                (Some(a), Some(b)) => cmp(a, b),
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => Ordering::Equal,
            }
        }
        let mut order: Vec<usize> = (0..rows.len()).collect();
        let descending = self.descending;
        match self.key {
            SortKey::Order => {
                if descending {
                    order.reverse();
                }
            }
            SortKey::Title => {
                let keys: Vec<String> = rows
                    .iter()
                    .map(|track| rows::source_title(track).to_lowercase())
                    .collect();
                order.sort_by(|&a, &b| {
                    missing_last(Some(&keys[a]), Some(&keys[b]), Ord::cmp, descending)
                });
            }
            SortKey::Artist => {
                let keys: Vec<Option<String>> =
                    rows.iter().map(|track| text(&track.artist)).collect();
                order.sort_by(|&a, &b| {
                    missing_last(keys[a].as_ref(), keys[b].as_ref(), Ord::cmp, descending)
                });
            }
            SortKey::Bpm | SortKey::Length => {
                let value = |track: &SourceTrack| {
                    if self.key == SortKey::Bpm {
                        track.bpm
                    } else {
                        track.duration_seconds
                    }
                    .filter(|value| value.is_finite() && *value > 0.0)
                };
                order.sort_by(|&a, &b| {
                    missing_last(
                        value(&rows[a]),
                        value(&rows[b]),
                        |a: f64, b: f64| a.total_cmp(&b),
                        descending,
                    )
                });
            }
        }
        order
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Purpose {
    AddToVenue,
    PlayVirtual,
    AddSource,
}

pub(crate) struct AddTracks {
    instance: u64,
    venue_id: String,
    purpose: Purpose,
    morph: MorphDialog<Route>,
    browser_rows: Rc<[TrackBrowserRow]>,
    /// [`Self::browser_rows`] narrowed to the filter, kept rather than
    /// derived: the filter changes on keystrokes, the frames in between are
    /// free.
    browser_shown: Rc<[TrackBrowserRow]>,
    browser_loaded: bool,
    browser_failed: bool,
    browser_generation: u64,
    source: Option<TrackSource>,
    source_library: Option<SourceLibrary>,
    playlists: Rc<[SourcePlaylist]>,
    source_scope: SourceRowScope,
    /// The rows as the source gave them: a playlist's own order.
    source_rows: Rc<[SourceTrack]>,
    /// The order the list shows [`Self::source_rows`] in, as indices into it.
    source_shown: Rc<[usize]>,
    source_sort: SourceSort,
    source_loaded: bool,
    source_failure: Option<SourceFailure>,
    source_generation: u64,
    source_row_generation: u64,
    selected: HashSet<String>,
    browser_filter: TextInput,
    source_filter: TextInput,
    sources_filter: TextInput,
    /// Which row the arrow keys are on, per list. Not a selection; the
    /// browser has no selection at all and the source list's is
    /// [`Self::selected`].
    browser_active: usize,
    source_active: usize,
    /// The arrows have moved the source list's cursor since the query was
    /// last edited. Space previews the cursor row then, and types a space
    /// otherwise — a query has to be able to contain one.
    source_navigating: bool,
    source_menu: bool,
    source_cursor: usize,
    /// A source started from its page and not kept yet, as what it replaced.
    /// Leaving without keeping it puts that back.
    on_trial: Option<Option<PerformSource>>,
    /// The Pro DJ Link player number Luma claims.
    player: u8,
    /// Bumped whenever a list's rows or order change, so its virtual rows
    /// rekey.
    version: u64,
    /// The morph's ticks left before the route it is flying to lands.
    flight_ticks: u8,
}

impl AddTracks {
    /// The row read in flight is over too: there is nothing to list.
    fn fail_source(&mut self, error: &LibraryError) {
        self.source_loaded = true;
        self.source_failure = Some(match error.command() {
            Some(CommandError::NotFound(message)) => SourceFailure::Missing(message.clone()),
            _ => {
                log::warn!("Could not read the source library: {error}");
                SourceFailure::Unreadable
            }
        });
    }

    fn new(instance: u64, venue_id: String, route: Route, purpose: Purpose) -> Self {
        Self {
            instance,
            venue_id,
            purpose,
            morph: MorphDialog::new(route.descriptor(false)),
            browser_rows: Rc::from(Vec::new()),
            browser_shown: Rc::from(Vec::new()),
            browser_loaded: false,
            browser_failed: false,
            browser_generation: 0,
            source: None,
            source_library: None,
            playlists: Rc::from(Vec::new()),
            source_scope: SourceRowScope::All,
            source_rows: Rc::from(Vec::new()),
            source_shown: Rc::from(Vec::new()),
            source_sort: SourceSort::default(),
            source_loaded: false,
            source_failure: None,
            source_generation: 0,
            source_row_generation: 0,
            selected: HashSet::new(),
            browser_filter: TextInput::search("Search all tracks…"),
            source_filter: TextInput::search("Search source…"),
            sources_filter: TextInput::search("Search sources…"),
            browser_active: 0,
            source_active: 0,
            source_navigating: false,
            source_menu: false,
            source_cursor: 0,
            on_trial: None,
            player: deck_sources::default_player(),
            version: 0,
            flight_ticks: 0,
        }
    }

    fn route(&self) -> Route {
        *self.morph.target_key()
    }

    fn parent(&self, route: Route) -> Option<Route> {
        match (route, self.purpose) {
            (Route::TrackBrowser, Purpose::AddSource) => Some(Route::Sources),
            _ => route.parent(),
        }
    }

    fn label(&self) -> &'static str {
        match self.purpose {
            Purpose::AddSource => "Add source dialog",
            Purpose::AddToVenue | Purpose::PlayVirtual => "Add tracks dialog",
        }
    }

    /// While the card flies, no control holds the keyboard: the new route's
    /// controls are inert until it lands, so focus waits for the landing.
    fn request(&mut self, route: Route, tx: &mut Tx) {
        let request = self
            .morph
            .request(route.descriptor(self.parent(route).is_some()));
        if request != morph::RouteRequest::Transitioning {
            self.focus_route(tx);
            return;
        }
        self.browser_filter.blur();
        self.source_filter.blur();
        self.sources_filter.blur();
        // `MorphDialog::tick` answers true when a flight starts and again
        // when it lands; under reduced motion it lands at once.
        let reduced = luma_core::runtime::Runtime::with(|runtime| runtime.reduced_motion);
        self.flight_ticks = if reduced { 1 } else { 2 };
    }

    fn focus_route(&mut self, tx: &mut Tx) {
        self.browser_filter.blur();
        self.source_filter.blur();
        self.sources_filter.blur();
        match self.route() {
            Route::TrackBrowser => self.browser_filter.focus(),
            Route::SourceLibrary => self.source_filter.focus(),
            Route::Sources => self.sources_filter.focus(),
            Route::Progress | Route::Connect(_) => tx.focus(SUBMIT_KEY, false),
        }
    }

    fn browser_query(&self) -> &str {
        self.browser_filter.text()
    }

    /// Call wherever the library or the filter changes — the two writes are
    /// the whole contract.
    fn refilter_browser(&mut self) {
        let query = self.browser_query().trim().to_lowercase();
        self.browser_shown = if query.is_empty() {
            Rc::clone(&self.browser_rows)
        } else {
            self.browser_rows
                .iter()
                .filter(|track| crate::tracks::matches(track, &query))
                .cloned()
                .collect()
        };
        self.version = self.version.wrapping_add(1);
    }

    fn set_source_rows(&mut self, rows: impl Into<Rc<[SourceTrack]>>) {
        self.source_rows = rows.into();
        self.resort_source();
    }

    fn resort_source(&mut self) {
        self.source_shown = self.source_sort.order(&self.source_rows).into();
        self.version = self.version.wrapping_add(1);
    }

    fn active_source_track(&self) -> Option<&SourceTrack> {
        self.source_shown
            .get(self.source_active)
            .map(|&index| &self.source_rows[index])
    }

    fn source_query(&self) -> &str {
        match &self.source_scope {
            SourceRowScope::Search(query) => query,
            SourceRowScope::All | SourceRowScope::Playlist(_) => "",
        }
    }

    fn active_playlist(&self) -> Option<&str> {
        match &self.source_scope {
            SourceRowScope::Playlist(id) => Some(id),
            SourceRowScope::All | SourceRowScope::Search(_) => None,
        }
    }

    fn row_count(&self, route: Route) -> usize {
        match route {
            Route::TrackBrowser => self.browser_shown.len(),
            Route::SourceLibrary => self.source_shown.len(),
            Route::Sources => self.shown_sources().len(),
            Route::Progress | Route::Connect(_) => 0,
        }
    }

    fn query_is_empty(&self, route: Route) -> bool {
        match route {
            Route::TrackBrowser => self.browser_filter.is_empty(),
            Route::SourceLibrary => self.source_filter.is_empty(),
            Route::Sources => self.sources_filter.is_empty(),
            Route::Progress | Route::Connect(_) => true,
        }
    }

    fn begin_source_row_read(&mut self, scope: SourceRowScope) -> u64 {
        self.source_row_generation = self
            .source_row_generation
            .checked_add(1)
            .expect("source row generation exhausted");
        self.source_scope = scope;
        self.source_loaded = false;
        self.source_failure = None;
        self.selected.clear();
        self.source_row_generation
    }
}

pub(crate) fn dialog(s: &Luma) -> Option<&AddTracks> {
    ours(s).then(|| library(s).dialog.as_ref()).flatten()
}

pub(crate) fn dialog_mut(s: &mut Luma) -> Option<&mut AddTracks> {
    if !ours(s) {
        return None;
    }
    library_mut(s).dialog.as_mut()
}

fn ours(s: &Luma) -> bool {
    matches!(&s.shell.overlay, Some(Overlay::Area(area)) if area.context == context::ADD_TRACKS)
}

fn open(s: &mut Luma, route: Route, purpose: Purpose, tx: &mut Tx) {
    let Some(venue_id) = crate::tracks::page(s).map(|tracks| tracks.venue_id().to_string()) else {
        return;
    };
    let me = library_mut(s);
    me.next_dialog = me.next_dialog.wrapping_add(1);
    let mut state = AddTracks::new(me.next_dialog, venue_id, route, purpose);
    state.focus_route(tx);
    me.dialog = Some(state);
    s.open_overlay(AreaOverlay {
        context: context::ADD_TRACKS,
        view,
        dismiss: Some(close),
    });
    browser::refresh_open_track_browser(s);
}

/// A source still on trial was not kept, and a preview
/// belongs to the dialog.
pub(crate) fn close(s: &mut Luma, tx: &mut Tx) {
    if !ours(s) {
        library_mut(s).dialog = None;
        return;
    }
    deck_sources::abandon_source_trial(s, tx);
    library_mut(s).dialog = None;
    s.shell.overlay = None;
    preview::reap_preview(s, tx);
}

fn view(s: &Luma, _cx: &mut Cx<Luma>) -> El {
    let Some(state) = library(s).dialog.as_ref() else {
        return rune::el();
    };
    // A modal: the keyboard is always inside the card — on a route's field
    // or, mid-flight, on nothing but the card.
    morph::card(&state.morph, state.label(), |route| {
        route_content(s, state, *route)
    })
    .agent_focused(true)
}

fn route_content(s: &Luma, state: &AddTracks, route: Route) -> El {
    let activity = library(s).import.as_ref();
    let source_view = deck_sources::source_view(s);
    let body = match route {
        Route::TrackBrowser => browser::track_browser(s, state),
        Route::SourceLibrary => source::source_library(s, state),
        Route::Progress => progress::import_progress(s, activity),
        Route::Sources => deck_sources::source_list(state),
        Route::Connect(kind) => deck_sources::connect_page(state, kind, source_view.as_ref()),
    };
    let connect = match route {
        Route::Connect(kind) => Some(deck_sources::connect_legend(
            state,
            kind,
            source_view.as_ref(),
        )),
        _ => None,
    };
    palette::palette(s, state, activity, route, connect, body)
}

pub(crate) fn on_frame(s: &mut Luma, now: f64, tx: &mut Tx) -> bool {
    let mut changed = false;
    if let Some(state) = dialog_mut(s) {
        let reduced = luma_core::runtime::Runtime::with(|runtime| runtime.reduced_motion);
        if state.morph.tick(now, reduced, tx) {
            changed = true;
            state.flight_ticks = state.flight_ticks.saturating_sub(1);
            if state.flight_ticks == 0 {
                state.focus_route(tx);
            }
        }
    }
    preview::reap_preview(s, tx) || changed
}

#[cfg(test)]
mod tests {
    use super::{SortKey, SourceSort};
    use luma_core::library::SourceTrack;

    fn track(title: &str, artist: Option<&str>, bpm: Option<f64>) -> SourceTrack {
        SourceTrack {
            id: title.to_string(),
            file_path: None,
            filename: None,
            title: Some(title.to_string()),
            artist: artist.map(str::to_string),
            album: None,
            bpm,
            duration_seconds: None,
            art: None,
        }
    }

    #[test]
    fn sorting_keeps_missing_values_last_both_ways_and_flips_on_repeat() {
        let rows = [
            track("b", None, Some(120.0)),
            track("a", Some("Zed"), None),
            track("c", Some("amy"), Some(90.0)),
        ];
        let by_bpm = SourceSort::default().choose(SortKey::Bpm);
        assert_eq!(by_bpm.order(&rows), [2, 0, 1]);
        let by_bpm_down = by_bpm.choose(SortKey::Bpm);
        assert_eq!(by_bpm_down.order(&rows), [0, 2, 1]);
        let by_artist = by_bpm_down.choose(SortKey::Artist);
        assert_eq!(by_artist.order(&rows), [2, 1, 0]);
        assert_eq!(SourceSort::default().order(&rows), [0, 1, 2]);
        let by_title = SourceSort::default().choose(SortKey::Title);
        assert_eq!(by_title.order(&rows), [1, 0, 2]);
    }
}
