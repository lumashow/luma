use std::rc::Rc;

use luma_core::keymap::Action;
use luma_core::workspace::Target;
use luma_core::{Area, Event, Luma};
use luma_ui::text_input::TextInput;
use rune::Tx;

mod add_tracks;
mod tracks;

pub use add_tracks::import_status;
pub use tracks::view as track_list;

pub const AREA: Area = Area::new("library")
    .install(|s| s.insert_area(Library::new()))
    .on_action(on_action)
    .on_event(on_event)
    .on_frame(add_tracks::on_frame);

pub(crate) struct Library {
    pub(crate) tracks: Option<tracks::Tracks>,
    /// The person's, not the venue's: they carry over.
    pub(crate) widths: [f32; 2],
    pub(crate) search: TextInput,
    pub(crate) folder_field: TextInput,
    pub(crate) score_field: TextInput,
    pub(crate) dialog: Option<add_tracks::AddTracks>,
    pub(crate) import: Option<add_tracks::TrackImportActivity>,
    pub(crate) next_import: u64,
    pub(crate) next_dialog: u64,
    pub(crate) preview: Option<add_tracks::SourcePreview>,
    pub(crate) art: add_tracks::ArtCache,
    pub(crate) watching_imports: bool,
    pub(crate) orphan_field: TextInput,
    venue_generation: u64,
}

impl Library {
    fn new() -> Self {
        let mut search = TextInput::search(tracks::PLACEHOLDER);
        search.set_text_size(tracks::HEADER_TEXT);
        Self {
            tracks: None,
            widths: tracks::DEFAULT_WIDTHS,
            search,
            folder_field: TextInput::search("Folder name"),
            score_field: TextInput::search("Score name"),
            dialog: None,
            import: None,
            next_import: 0,
            next_dialog: 0,
            preview: None,
            art: add_tracks::ArtCache::default(),
            watching_imports: false,
            orphan_field: TextInput::search(""),
            venue_generation: 0,
        }
    }
}

pub(crate) fn library(s: &Luma) -> &Library {
    s.area::<Library>()
}

pub(crate) fn library_mut(s: &mut Luma) -> &mut Library {
    s.area_mut::<Library>()
}

fn on_action(s: &mut Luma, action: Action, tx: &mut Tx) -> bool {
    match action {
        Action::AddTracks => {
            add_tracks::show_add_tracks(s, tx);
            true
        }
        Action::NewScore => tracks::scores::new_score(s, tx),
        Action::ShowTrackList => tracks::open_track_list(s, tx),
        Action::NewTab => tracks::new_tab(s),
        Action::ImportTracks => add_tracks::chord(s, tx),
        _ => false,
    }
}

fn on_event(s: &mut Luma, event: &Event, tx: &mut Tx) {
    match event {
        Event::OpenVenue(venue) => tracks::open_venue(s, venue.clone(), tx),
        Event::DocumentsChanged => tracks::scores::refresh_score_listing(s),
        // The list is re-read each time it is brought forward, so a score
        // edited in front of it needs nothing. It is already forward in two
        // cases: a tab has just closed onto it, and that tab's last write
        // lands after it has.
        Event::Closed(Target::Score { .. }) | Event::ScoreSaved
            if tracks::front_track(s).is_none() =>
        {
            tracks::scores::refresh_score_listing(s);
        }
        Event::ReplicaChanged(tables) => {
            // A download of `drafts` alone is a subagent's scratch copy.
            if tables.iter().any(|table| table != "drafts") {
                tracks::scores::refresh_score_listing(s);
            }
        }
        Event::RevealTrack(track) => tracks::reveal_track(s, track, tx),
        Event::ChooseTrackToPlay => add_tracks::show_track_to_play(s, tx),
        Event::ConnectDecks(kind) => add_tracks::connect_source(s, *kind, tx),
        Event::ShowSources => add_tracks::show_source_dialog(s, tx),
        Event::ShowTrackImport => add_tracks::show_track_import(s, tx),
        Event::SignedOut => {
            add_tracks::stop_source_preview(s, tx);
            let me = library_mut(s);
            me.import = None;
            me.dialog = None;
            me.tracks = None;
            s.tracks.replace(Rc::from(Vec::new()));
        }
        _ => {}
    }
}
