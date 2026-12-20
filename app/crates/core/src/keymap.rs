use std::collections::BTreeMap;

use rune::{Chord, KeyEvent};

/// A region declares a context by keying its root element with it
/// (`.key(context::TRACK_EDITOR)`), and a binding scoped to it is live while
/// focus is inside that element (`Tx::focus_within`). Overlay contexts come
/// from [`crate::shell::Overlay::context`] instead.
pub mod context {
    pub const ROOT: &str = "Luma";
    pub const THREAD: &str = "Thread";
    pub const WORKSPACE: &str = "Workspace";
    pub const TRACKS: &str = "Tracks";
    pub const TRACK_EDITOR: &str = "TrackEditor";
    pub const CLIP_GRAPH: &str = "ClipGraph";
    pub const VISUALIZER: &str = "Visualizer";
    pub const VISUALIZER_FULLSCREEN: &str = "VisualizerFullscreen";
    pub const PATCH: &str = "Patch";
    pub const STAGE: &str = "Stage";
    pub const PERFORM: &str = "Perform";
    pub const MVR: &str = "MVR";
    pub const VENUES: &str = "Venues";
    /// Not an overlay but the page's content; it owns the keyboard the way a
    /// dialog does, so it is listed with them.
    pub const SETTINGS: &str = "Settings";
    pub const ADD_TRACKS: &str = "AddTracks";
    pub const CHAT_HISTORY: &str = "ChatHistory";
    pub const SUBAGENTS: &str = "Subagents";
    pub const FIXTURE_PICKER: &str = "FixturePicker";
    pub const PATTERN_INSERT: &str = "PatternInsert";
    pub const CONFIRM: &str = "Confirm";
    pub const UPDATE_READY: &str = "UpdateReady";
    pub const QUIT_SYNC: &str = "QuitSync";
    pub const SHOW_EXPORT: &str = "ShowExport";
    pub const REPORT: &str = "Report";
    pub const OUTPUT: &str = "Output";
    pub const SIGN_IN: &str = "SignIn";

    /// The shell's bindings are off inside any of them
    /// and Escape is on inside every one; one list keeps the two agreeing.
    pub const DIALOGS: [&str; 14] = [
        MVR,
        VENUES,
        SETTINGS,
        ADD_TRACKS,
        CHAT_HISTORY,
        SUBAGENTS,
        FIXTURE_PICKER,
        PATTERN_INSERT,
        CONFIRM,
        UPDATE_READY,
        QUIT_SYNC,
        SHOW_EXPORT,
        REPORT,
        OUTPUT,
    ];
}

macro_rules! actions {
    ($($name:ident),* $(,)?) => {
        /// A key is one way to ask for an action; `luma-perf` names one
        /// instead (`"luma::PlayPause"`), through [`Action::parse`].
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum Action { $($name),* }

        impl Action {
            pub const ALL: &'static [Action] = &[$(Action::$name),*];

            pub fn name(self) -> &'static str {
                match self { $(Action::$name => concat!("luma::", stringify!($name))),* }
            }
        }
    };
}

actions!(
    PlayPause,
    ToggleSourcePreview,
    SeekSourcePreviewBack,
    SeekSourcePreviewForward,
    DismissOverlay,
    ToggleAgent,
    ShowRig,
    ShowArrange,
    ShowLive,
    ShowTrackList,
    OpenClipGraph,
    OpenSettings,
    ToggleVisualizer,
    ToggleVisualizerFullscreen,
    DismissVisualizerFullscreen,
    Quit,
    CloseWindow,
    HideLuma,
    HideOthers,
    ShowAll,
    Minimize,
    Zoom,
    ToggleFullScreen,
    About,
    CheckForUpdates,
    OpenSource,
    ReportProblem,
    AddTracks,
    NewScore,
    Undo,
    Redo,
    Cut,
    Copy,
    Paste,
    SelectAll,
    DuplicateSubtree,
    CancelBuild,
    GizmoTranslate,
    GizmoRotate,
    DeleteStageElement,
    AddStageElement,
    ZoomStageIn,
    ZoomStageOut,
    FocusStageSelection,
    ExportStageCamera,
    FollowPlayhead,
    ToggleLoopRegion,
    DeleteClips,
    SplitClips,
    DuplicateClips,
    MoveClipsUp,
    MoveClipsDown,
    FitLanes,
    NextInsertOption,
    PrevInsertOption,
    CommitInsertOption,
    CreateVenue,
    JoinVenue,
    ShareVenue,
    CopyShareCode,
    ImportTracks,
    NewTab,
    NextTab,
    PreviousTab,
    ShowTab1,
    ShowTab2,
    ShowTab3,
    ShowTab4,
    ShowTab5,
    ShowTab6,
    ShowTab7,
    ShowTab8,
    ShowLastTab,
);

impl Action {
    pub fn parse(name: &str) -> Option<Action> {
        Action::ALL
            .iter()
            .copied()
            .find(|action| action.name() == name)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    App,
    Shell,
    Timeline,
    Undoable,
    Transport,
    Stage,
    Room,
    Framing,
    Venues,
    VenuesUntyped,
    AddTracks,
}

pub trait Contexts {
    fn within(&self, context: &str) -> bool;
    fn typing(&self) -> bool;
}

impl Scope {
    pub fn live(self, at: &impl Contexts, types: bool) -> bool {
        use context::*;
        let any = |names: &[&str]| names.iter().any(|name| at.within(name));
        let no_text = !at.typing();
        let scoped = match self {
            Scope::App => true,
            Scope::Shell => !any(&DIALOGS) && !at.within(VISUALIZER_FULLSCREEN),
            Scope::Timeline => no_text && at.within(TRACK_EDITOR),
            Scope::Undoable => no_text && any(&[TRACK_EDITOR, CLIP_GRAPH, STAGE]),
            Scope::Transport => no_text && any(&[TRACK_EDITOR, VISUALIZER]),
            Scope::Stage => no_text && at.within(STAGE),
            Scope::Room => no_text && at.within(VISUALIZER),
            Scope::Framing => no_text && any(&[STAGE, VISUALIZER_FULLSCREEN]),
            Scope::Venues => at.within(VENUES),
            Scope::VenuesUntyped => no_text && at.within(VENUES),
            Scope::AddTracks => at.within(ADD_TRACKS),
        };
        scoped && !(types && at.typing())
    }
}

pub struct Shortcut {
    /// Stable across releases: an [`Overrides`] key. Never rename one.
    pub id: &'static str,
    pub title: &'static str,
    pub group: &'static str,
    /// The default keys, spelled like `secondary-shift-z`, first the
    /// one a hint shows.
    pub keys: &'static [&'static str],
    pub scope: Scope,
    pub action: Action,
}

macro_rules! row {
    ($id:literal, $title:literal, $group:literal, [$($key:literal),*], $scope:ident, $action:ident) => {
        Shortcut {
            id: $id,
            title: $title,
            group: $group,
            keys: &[$($key),*],
            scope: Scope::$scope,
            action: Action::$action,
        }
    };
}

/// Every rebindable shortcut, in the order Settings lists them.
#[rustfmt::skip]
pub const SHORTCUTS: &[Shortcut] = &[
    row!("app.settings", "Open settings", "General", ["secondary-,"], Shell, OpenSettings),
    row!("app.quit", "Quit Luma", "General", ["secondary-q"], App, Quit),
    row!("view.agent", "Show or hide the agent panel", "View", ["secondary-b"], Shell, ToggleAgent),
    row!("view.song_list", "Track list", "View", ["secondary-p"], Shell, ShowTrackList),
    // Not a bare letter: the track editor's alphabet is already spoken for,
    // and this reshapes the column that editor sits in.
    row!("view.visualizer", "Show or hide the visualizer", "View", ["secondary-shift-v"], Shell, ToggleVisualizer),
    row!("view.fullscreen", "Fullscreen visualizer", "View", ["shift-f"], Room, ToggleVisualizerFullscreen),
    row!("mode.rig", "Rig", "Modes", ["1"], Shell, ShowRig),
    row!("mode.arrange", "Arrange", "Modes", ["2"], Shell, ShowArrange),
    row!("mode.live", "Live", "Modes", ["3"], Shell, ShowLive),
    row!("app.hide", "Hide Luma", "Window", ["secondary-h"], App, HideLuma),
    row!("app.hide_others", "Hide other apps", "Window", ["alt-secondary-h"], App, HideOthers),
    // The shell's, not the app's: over a dialog or the fullscreen room the
    // chord belongs to what is up. Over an open track it closes the track's
    // tab, as a browser's does.
    row!("window.close", "Close the tab or the window", "Window", ["secondary-w"], Shell, CloseWindow),
    row!("window.minimize", "Minimize the window", "Window", ["secondary-m"], App, Minimize),
    row!("window.fullscreen", "Full screen", "Window", ["ctrl-cmd-f"], App, ToggleFullScreen),
    // The ids say `arrange.` because that is where these began; an id is a
    // stored rebind's key and never changes.
    row!("arrange.undo", "Undo", "Edit", ["secondary-z", "ctrl-z"], Undoable, Undo),
    row!("arrange.redo", "Redo", "Edit", ["secondary-shift-z", "ctrl-shift-z"], Undoable, Redo),
    row!("arrange.cut", "Cut", "Edit", ["secondary-x", "ctrl-x"], Timeline, Cut),
    row!("arrange.copy", "Copy", "Edit", ["secondary-c", "ctrl-c"], Timeline, Copy),
    row!("arrange.paste", "Paste", "Edit", ["secondary-v", "ctrl-v"], Timeline, Paste),
    row!("edit.select_all", "Select all", "Edit", ["secondary-a"], Shell, SelectAll),
    row!("arrange.play", "Play or pause", "Arrange", ["space"], Transport, PlayPause),
    row!("arrange.follow", "Follow the playhead", "Arrange", ["f"], Timeline, FollowPlayhead),
    row!("arrange.fit", "Fit every lane", "Arrange", ["h"], Timeline, FitLanes),
    row!("arrange.loop", "Loop the selection", "Arrange", ["secondary-l", "ctrl-l"], Timeline, ToggleLoopRegion),
    row!("arrange.split", "Split at the cursor", "Arrange", ["secondary-e", "ctrl-e"], Timeline, SplitClips),
    row!("arrange.duplicate", "Duplicate", "Arrange", ["secondary-d", "ctrl-d"], Timeline, DuplicateClips),
    row!("arrange.delete", "Delete", "Arrange", ["delete", "backspace"], Timeline, DeleteClips),
    row!("arrange.move_up", "Move up a lane", "Arrange", ["alt-up"], Timeline, MoveClipsUp),
    row!("arrange.move_down", "Move down a lane", "Arrange", ["alt-down"], Timeline, MoveClipsDown),
    row!("rig.add", "Add an element", "Rig", ["a"], Stage, AddStageElement),
    row!("rig.duplicate", "Duplicate", "Rig", ["secondary-d"], Stage, DuplicateSubtree),
    row!("rig.delete", "Delete", "Rig", ["delete", "backspace"], Stage, DeleteStageElement),
    row!("rig.move", "Move tool", "Rig", ["w"], Stage, GizmoTranslate),
    row!("rig.rotate", "Rotate tool", "Rig", ["e"], Stage, GizmoRotate),
    row!("room.frame", "Frame the selection or the rig", "Visualizer", ["f"], Framing, FocusStageSelection),
    row!("room.zoom_in", "Zoom in", "Visualizer", ["="], Room, ZoomStageIn),
    row!("room.zoom_out", "Zoom out", "Visualizer", ["-"], Room, ZoomStageOut),
    row!("room.export_camera", "Export the camera", "Visualizer", ["secondary-shift-e"], Room, ExportStageCamera),
    row!("venues.create", "Create a venue", "Venues", ["secondary-enter"], Venues, CreateVenue),
    row!("venues.join", "Join with a code", "Venues", ["secondary-j"], Venues, JoinVenue),
    row!("venues.share", "Share a venue", "Venues", ["secondary-i"], Venues, ShareVenue),
    row!("venues.copy_code", "Copy the share code", "Venues", ["secondary-c"], VenuesUntyped, CopyShareCode),
    row!("add_tracks.import", "Import", "Add tracks", ["secondary-enter"], AddTracks, ImportTracks),
    row!("tabs.new", "New tab", "Tabs", ["secondary-t"], Shell, NewTab),
    row!("tabs.next", "Next tab", "Tabs", ["ctrl-tab", "secondary-shift-]"], Shell, NextTab),
    row!("tabs.previous", "Previous tab", "Tabs", ["ctrl-shift-tab", "secondary-shift-["], Shell, PreviousTab),
];

/// Not synced; a keyboard is a machine's.
pub type Overrides = BTreeMap<String, Vec<String>>;

pub const OVERRIDES_KEY: &str = "shortcuts";

/// The bindings outside the table: Escape, which dismisses whatever is
/// innermost and is not a person's to move, the insertion menu's walk, and
/// the tab digits every browser has.
#[derive(Clone, Copy)]
enum Fixed {
    InsertMenu,
    Tabs,
    Editing,
    Escape,
    Dialog,
    Stage,
    Fullscreen,
}

const FIXED: &[(&str, Action, Fixed)] = &[
    ("down", Action::NextInsertOption, Fixed::InsertMenu),
    ("up", Action::PrevInsertOption, Fixed::InsertMenu),
    ("enter", Action::CommitInsertOption, Fixed::InsertMenu),
    ("escape", Action::DismissOverlay, Fixed::InsertMenu),
    ("down", Action::NextInsertOption, Fixed::Editing),
    ("up", Action::PrevInsertOption, Fixed::Editing),
    ("enter", Action::CommitInsertOption, Fixed::Editing),
    // The builder's rung comes before the shell's: the deeper key
    // context wins, and the room under Rig is inside the shell.
    ("escape", Action::CancelBuild, Fixed::Stage),
    ("escape", Action::DismissOverlay, Fixed::Escape),
    ("escape", Action::DismissOverlay, Fixed::Dialog),
    (
        "escape",
        Action::DismissVisualizerFullscreen,
        Fixed::Fullscreen,
    ),
    ("secondary-1", Action::ShowTab1, Fixed::Tabs),
    ("secondary-2", Action::ShowTab2, Fixed::Tabs),
    ("secondary-3", Action::ShowTab3, Fixed::Tabs),
    ("secondary-4", Action::ShowTab4, Fixed::Tabs),
    ("secondary-5", Action::ShowTab5, Fixed::Tabs),
    ("secondary-6", Action::ShowTab6, Fixed::Tabs),
    ("secondary-7", Action::ShowTab7, Fixed::Tabs),
    ("secondary-8", Action::ShowTab8, Fixed::Tabs),
    ("secondary-9", Action::ShowLastTab, Fixed::Tabs),
];

impl Fixed {
    fn live(self, at: &impl Contexts) -> bool {
        use context::*;
        match self {
            Fixed::InsertMenu => at.within(PATTERN_INSERT),
            Fixed::Tabs => Scope::Shell.live(at, false),
            Fixed::Editing => at.within(TRACK_EDITOR) && !at.typing(),
            Fixed::Escape => !at.typing() && !at.within(VISUALIZER_FULLSCREEN),
            Fixed::Dialog => DIALOGS.iter().any(|name| at.within(name)),
            Fixed::Stage => at.within(STAGE),
            Fixed::Fullscreen => at.within(VISUALIZER_FULLSCREEN),
        }
    }
}

/// The bindings outside the table that hold their key at `at`, so the
/// shortcut editor can refuse a key Escape or the insertion walk owns there.
pub fn fixed_live(at: &impl Contexts) -> impl Iterator<Item = (&'static str, Action)> + '_ {
    FIXED
        .iter()
        .filter(move |(_, _, fixed)| fixed.live(at))
        .map(|(key, action, _)| (*key, *action))
}

impl Shortcut {
    pub fn by_id(id: &str) -> Option<&'static Shortcut> {
        SHORTCUTS.iter().find(|row| row.id == id)
    }

    pub fn of(action: Action) -> Option<&'static Shortcut> {
        SHORTCUTS.iter().find(|row| row.action == action)
    }

    pub fn keys<'a>(&'a self, overrides: &'a Overrides) -> Vec<&'a str> {
        match overrides.get(self.id) {
            Some(keys) => keys.iter().map(String::as_str).collect(),
            None => self.keys.to_vec(),
        }
    }
}

/// `None` for a key that does not parse, which binds nothing (a stored rebind
/// from a build that spelled keys differently).
pub fn chord(key: &str) -> Option<(Chord, bool)> {
    let (spec, types) = spec(key)?;
    Some((Chord::parse(&spec).ok()?, types))
}

pub fn menu_key(key: &str) -> Option<rune::Shortcut> {
    spec(key)?.0.parse().ok()
}

fn spec(key: &str) -> Option<(String, bool)> {
    let (mods, name) = match key.strip_suffix("--") {
        Some(mods) => (mods, "-"),
        None if key == "-" => ("", "-"),
        None => key.rsplit_once('-').unwrap_or(("", key)),
    };
    let mut spec = Vec::new();
    let mut types = true;
    for modifier in mods.split('-').filter(|m| !m.is_empty()) {
        spec.push(match modifier {
            "secondary" => "mod",
            "cmd" | "platform" => "super",
            "ctrl" => "ctrl",
            "alt" => "alt",
            "shift" => "shift",
            _ => return None,
        });
        types &= modifier == "shift";
    }
    let name = match name {
        "," => "comma",
        "-" => "minus",
        "=" => "equal",
        other => other,
    };
    spec.push(name);
    Some((spec.join("+"), types))
}

pub fn resolve(event: &KeyEvent, at: &impl Contexts, overrides: &Overrides) -> Option<Action> {
    let hit = |key: &str| chord(key).filter(|(chord, _)| chord.matches(event));
    for (key, action, fixed) in FIXED {
        if hit(key).is_some() && fixed.live(at) {
            return Some(*action);
        }
    }
    SHORTCUTS.iter().find_map(|row| {
        row.keys(overrides).into_iter().find_map(|key| {
            let (_, types) = hit(key)?;
            row.scope.live(at, types).then_some(row.action)
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn ids_and_actions_are_each_used_once() {
        let mut ids = HashSet::new();
        let mut actions = HashSet::new();
        for row in SHORTCUTS {
            assert!(ids.insert(row.id), "two rows are {}", row.id);
            assert!(actions.insert(row.action), "two rows bind {:?}", row.action);
            assert!(!row.keys.is_empty(), "{} has no default key", row.id);
        }
    }

    #[test]
    fn every_default_key_parses() {
        for row in SHORTCUTS {
            for key in row.keys {
                assert!(chord(key).is_some(), "{} cannot bind {key}", row.id);
            }
        }
    }

    #[test]
    fn every_fixed_key_parses() {
        for (key, action, _) in FIXED {
            assert!(chord(key).is_some(), "{action:?} cannot bind {key}");
        }
    }

    #[test]
    fn every_action_name_parses_back() {
        for action in Action::ALL {
            assert_eq!(Action::parse(action.name()), Some(*action));
        }
    }

    #[test]
    fn an_override_replaces_the_defaults() {
        let undo = Shortcut::by_id("arrange.undo").unwrap();
        assert_eq!(undo.keys(&Overrides::new()), ["secondary-z", "ctrl-z"]);
        let mut overrides = Overrides::new();
        overrides.insert("arrange.undo".into(), vec!["alt-u".into()]);
        assert_eq!(undo.keys(&overrides), ["alt-u"]);
    }
}
