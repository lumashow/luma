use crate::workspace::Target;

/// A request names what should happen and the area that owns it acts; every
/// area hears every event.
#[derive(Clone, Debug)]
pub enum Event {
    ReplicaChanged(Vec<String>),
    /// Analysis went a step further on these tracks, by track id, or ended.
    AnalysisMoved(Vec<String>),
    Closed(Target),
    VenueFocused(Option<String>),
    SignedIn,
    DocumentsChanged,
    /// An edit made in Arrange has been written to its score. The editor
    /// already shows it, so unlike `DocumentsChanged` nothing reloads a
    /// document for it; it is for what summarises scores.
    ScoreSaved,
    SuggestToAgent(String),
    Comment {
        target: Target,
        comment: luma_lib::agent::Comment,
        send: bool,
    },
    ChatSettings {
        compact_turns: bool,
        escape_stops_turn: bool,
    },
    SignedOut,
    Open {
        target: Target,
        thread: Option<String>,
    },
    FollowSource(Option<luma_lib::models::perform::PerformSource>),
    EditLiveLayout,
    ChooseTrackToPlay,
    ConnectDecks(DeckKind),
    Quitting,
    /// Every area hears it, so each drops or keeps what it holds for the venue
    /// it left.
    OpenVenue(luma_lib::models::venues::Venue),
    SignOut,
    /// `restore_score` is false when the window arrived for another score than
    /// the saved one.
    CatalogueLoaded {
        venue: String,
        tracks: Vec<String>,
        restore_score: bool,
    },
    ScoreRenamed {
        score: String,
        name: String,
    },
    /// New tracks are in the library, their analysis queued.
    TracksImported,
    ShowTrackImport,
    ShowSources,
    RevealTrack(String),
    /// A source preview took the player (true) or gave it back (false).
    PreviewPlayer(bool),
    PlayVirtual(String),
    LightsSelected {
        venue: String,
        fixtures: Vec<String>,
    },
    /// `groups` is (id, name).
    OpenFixturePicker {
        venue: String,
        groups: Vec<(String, String)>,
        selection: luma_lib::models::selection::Selection,
    },
    FixturesPicked(luma_lib::models::selection::Selection),
    LasersShown {
        venue: String,
        rig: luma_lib::laser::LaserRig,
    },
    LaserTest(Option<String>),
    VenueWritten {
        venue: String,
    },
    /// Sent before the `VenueWritten` of an edit made outside the stage: the
    /// stage files the graph it still holds as one step of its undo.
    RememberVenue {
        venue: String,
    },
    /// What was made on it draws nothing any more. The window makes a new one,
    /// and the stage says when it is there ([`crate::stage_links::WaveformLink`]).
    GpuLost,
    ShowStage(String),
    OpenStageChooser,
    /// Chat's two settings also go as `ChatSettings`.
    SettingsRead(std::sync::Arc<luma_lib::settings::AppSettings>),
    ExportShow(ShowSource),
    OpenRigOutput,
}

#[derive(Clone, Debug)]
pub struct ShowSource {
    pub track_name: String,
    /// In seconds.
    pub duration: f32,
    pub score_id: String,
    /// The editor's working copy, so the file lights what the stage lights.
    pub score: Option<luma_patterns::Score>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeckKind {
    ProDjLink,
    StageLinq,
    Rekordbox,
    Virtual,
}
