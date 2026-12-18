//! A source starts following when its page opens, because that is how it
//! finds anything. Until Return keeps it, it is on trial: leaving the page, or
//! the dialog, puts back what was followed before.

use luma_core::events::DeckKind;
use luma_core::workspace::{Mode, Target};
use luma_core::{Event, Luma};
use luma_lib::models::perform::PerformSource;
use luma_ui::float::{self, RowState};
use luma_ui::icons::IconName;
use luma_ui::node::{AgentNode as _, Role};
use luma_ui::{Enabled, fonts, ladder, motion};
use rune::{El, Tx, col, el, row, text};

use super::rows::empty_body;
use super::{AddTracks, Purpose, Route, SUBMIT_KEY, dialog_mut};

/// The Pro DJ Link player number Luma claims unless told otherwise.
const DEFAULT_PLAYER: u8 = 5;
const PLAYERS: std::ops::RangeInclusive<u8> = 1..=6;
const SOURCE_ROW_HEIGHT: f32 = 48.0;
const SEARCH_PULSE_MS: u64 = 1400;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum SourceKind {
    Virtual,
    StageLinq,
    ProDjLink,
    Rekordbox,
}

impl SourceKind {
    pub(super) const ALL: [Self; 4] = [
        Self::Virtual,
        Self::StageLinq,
        Self::ProDjLink,
        Self::Rekordbox,
    ];

    fn of(source: &PerformSource) -> Self {
        match source {
            PerformSource::Virtual => Self::Virtual,
            PerformSource::StageLinq => Self::StageLinq,
            PerformSource::ProDjLink { .. } => Self::ProDjLink,
            PerformSource::RkbxLink { .. } => Self::Rekordbox,
        }
    }

    fn of_deck(kind: DeckKind) -> Self {
        match kind {
            DeckKind::Virtual => Self::Virtual,
            DeckKind::StageLinq => Self::StageLinq,
            DeckKind::ProDjLink => Self::ProDjLink,
            DeckKind::Rekordbox => Self::Rekordbox,
        }
    }

    fn source(self, player: u8) -> PerformSource {
        match self {
            Self::Virtual => PerformSource::Virtual,
            Self::StageLinq => PerformSource::StageLinq,
            Self::ProDjLink => PerformSource::ProDjLink { device_num: player },
            Self::Rekordbox => PerformSource::RkbxLink { address: None },
        }
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Virtual => "Virtual",
            Self::StageLinq => "StageLinQ",
            Self::ProDjLink => "Pro DJ Link",
            Self::Rekordbox => "Rekordbox",
        }
    }

    fn description(self) -> &'static str {
        match self {
            Self::Virtual => "Play a track from your library",
            Self::StageLinq => "Denon DJ and Engine DJ players",
            Self::ProDjLink => "Pioneer CDJs on this network",
            Self::Rekordbox => "rekordbox on this computer",
        }
    }

    fn instructions(self) -> &'static str {
        match self {
            Self::Virtual => "Luma's own player is the deck.",
            Self::StageLinq => "Put this computer on the same network as your players.",
            Self::ProDjLink => {
                "Put this computer on the CDJs' network, as a player number no real deck uses."
            }
            Self::Rekordbox => "Run rkbx_link on this computer with osc.msg.n/time on.",
        }
    }

    fn searching(self) -> &'static str {
        match self {
            Self::Rekordbox => "Waiting for rkbx_link…",
            Self::ProDjLink => "Searching for CDJs…",
            Self::StageLinq => "Searching for players…",
            Self::Virtual => "Starting…",
        }
    }

    fn no_decks(self) -> &'static str {
        match self {
            Self::Virtual => "No track loaded",
            Self::Rekordbox => "Load a track in rekordbox",
            Self::StageLinq | Self::ProDjLink => "Load a track on a deck",
        }
    }
}

pub(crate) struct SourceView {
    followed: Option<PerformSource>,
    connected: bool,
    detail: String,
    problem: Option<String>,
    heard: bool,
    decks: usize,
}

struct Status {
    headline: String,
    line: String,
    connected: bool,
}

impl Status {
    fn waiting(kind: SourceKind) -> Self {
        Self {
            headline: kind.searching().into(),
            line: kind.instructions().into(),
            connected: false,
        }
    }
}

impl SourceView {
    fn follows(&self, kind: SourceKind) -> bool {
        self.followed
            .as_ref()
            .is_some_and(|source| SourceKind::of(source) == kind)
    }

    fn ready(&self, kind: SourceKind) -> bool {
        self.follows(kind) && self.connected && self.problem.is_none()
    }

    fn status(&self, kind: SourceKind) -> Status {
        if !self.follows(kind) {
            return Status::waiting(kind);
        }
        if self.ready(kind) {
            return Status {
                headline: "Connected".into(),
                line: match self.decks {
                    0 => kind.no_decks().to_string(),
                    1 => "1 deck".to_string(),
                    decks => format!("{decks} decks"),
                },
                connected: true,
            };
        }
        let headline = match self.detail.as_str() {
            found if !self.connected && !found.is_empty() && found != "Starting" => {
                found.to_string()
            }
            _ => kind.searching().to_string(),
        };
        // Until rkbx_link has been heard, "nothing heard" only repeats the
        // headline: how to start it is what helps.
        let line = match &self.problem {
            Some(problem) if self.heard || kind != SourceKind::Rekordbox => problem.clone(),
            _ => kind.instructions().to_string(),
        };
        Status {
            headline,
            line,
            connected: false,
        }
    }
}

impl AddTracks {
    pub(super) fn shown_sources(&self) -> Vec<SourceKind> {
        let query = self.sources_filter.text().trim().to_lowercase();
        SourceKind::ALL
            .into_iter()
            .filter(|kind| {
                kind.label().to_lowercase().contains(&query)
                    || kind.description().to_lowercase().contains(&query)
            })
            .collect()
    }
}

pub(super) fn source_view(s: &Luma) -> Option<SourceView> {
    if s.workspace.mode() != Mode::Live
        || !matches!(s.workspace.active(), Some(Target::Perform { .. }))
    {
        return None;
    }
    let follow = s.live_follow();
    Some(SourceView {
        followed: follow.and_then(|follow| follow.source.clone()),
        connected: follow.is_some_and(|follow| follow.connected),
        detail: follow.map_or_else(String::new, |follow| follow.detail.clone()),
        problem: follow.and_then(|follow| follow.problem.clone()),
        heard: follow.is_some_and(|follow| follow.last_heard_ms.is_some()),
        decks: follow.map_or(0, |follow| follow.decks.len()),
    })
}

fn followed_source(s: &Luma) -> Option<PerformSource> {
    source_view(s).and_then(|view| view.followed)
}

fn follow(s: &mut Luma, source: Option<PerformSource>, tx: &mut Tx) {
    s.emit(Event::FollowSource(source), tx);
}

pub(crate) fn show_source_dialog(s: &mut Luma, tx: &mut Tx) {
    let followed = followed_source(s);
    let route = followed.as_ref().map_or(Route::Sources, |source| {
        Route::Connect(SourceKind::of(source))
    });
    super::open(s, route, Purpose::AddSource, tx);
    if let (Some(PerformSource::ProDjLink { device_num }), Some(state)) = (followed, dialog_mut(s))
    {
        state.player = device_num;
    }
}

pub(crate) fn connect_source(s: &mut Luma, kind: DeckKind, tx: &mut Tx) {
    super::open(s, Route::Sources, Purpose::AddSource, tx);
    choose_deck_source(s, SourceKind::of_deck(kind), tx);
}

pub(super) fn choose_deck_source(s: &mut Luma, kind: SourceKind, tx: &mut Tx) {
    // A track has to be chosen first, and choosing one is what adds it.
    if kind == SourceKind::Virtual {
        super::navigation::route_to(s, Route::TrackBrowser, tx);
        return;
    }
    let followed = followed_source(s);
    let same = followed
        .as_ref()
        .is_some_and(|source| SourceKind::of(source) == kind);
    let Some(state) = dialog_mut(s) else {
        return;
    };
    let next = kind.source(state.player);
    if !same && state.on_trial.is_none() {
        state.on_trial = Some(followed);
    }
    state.request(Route::Connect(kind), tx);
    if !same {
        follow(s, Some(next), tx);
    }
}

pub(super) fn keep_source(s: &mut Luma, kind: SourceKind, tx: &mut Tx) {
    let ready = source_view(s).is_some_and(|view| view.ready(kind));
    let Some(state) = dialog_mut(s) else {
        return;
    };
    if state.on_trial.is_some() && !ready {
        return;
    }
    state.on_trial = None;
    super::close(s, tx);
}

pub(super) fn play_on_new_source(s: &mut Luma, track_id: &str, tx: &mut Tx) {
    if let Some(state) = dialog_mut(s) {
        state.on_trial = None;
    }
    let already = matches!(followed_source(s), Some(PerformSource::Virtual));
    super::close(s, tx);
    if !already {
        follow(s, Some(PerformSource::Virtual), tx);
    }
    s.emit(Event::PlayVirtual(track_id.to_string()), tx);
}

pub(super) fn abandon_source_trial(s: &mut Luma, tx: &mut Tx) {
    let Some(previous) = dialog_mut(s).and_then(|state| state.on_trial.take()) else {
        return;
    };
    follow(s, previous, tx);
}

fn disconnect_source(s: &mut Luma, tx: &mut Tx) {
    if let Some(state) = dialog_mut(s) {
        state.on_trial = None;
    }
    follow(s, None, tx);
    super::close(s, tx);
}

fn set_source_player(s: &mut Luma, player: u8, tx: &mut Tx) {
    let Some(state) = dialog_mut(s) else {
        return;
    };
    state.player = player;
    follow(s, Some(PerformSource::ProDjLink { device_num: player }), tx);
}

pub(super) const fn default_player() -> u8 {
    DEFAULT_PLAYER
}

pub(super) fn source_list(state: &AddTracks) -> El {
    let shown = state.shown_sources();
    if shown.is_empty() {
        return empty_body("No matching sources");
    }
    let rows = shown.into_iter().enumerate().map(|(index, kind)| {
        float::menu_row_on(
            float::Surface::Dialog,
            RowState::of(false, index == state.source_cursor),
            format!("library/add-source-{}", kind.label()),
        )
        .h(SOURCE_ROW_HEIGHT)
        .w_full()
        .on_press_tx(move |s: &mut Luma, tx| choose_deck_source(s, kind, tx))
        .child(float::row_text(
            kind.label().to_string(),
            Some(kind.description()),
        ))
        .agent_node(Role::Row, kind.label())
    });
    float::viewport().child(float::list().children(rows))
}

pub(super) struct ConnectLegend {
    /// What Return does, when it does anything.
    pub(super) keep: Option<&'static str>,
    pub(super) actions: Option<El>,
}

pub(super) fn connect_legend(
    state: &AddTracks,
    kind: SourceKind,
    view: Option<&SourceView>,
) -> ConnectLegend {
    let on_trial = state.on_trial.is_some();
    let ready = view.is_some_and(|view| view.ready(kind));
    let keep = match (on_trial, ready) {
        (true, true) => Some("Add source"),
        (true, false) => None,
        (false, _) => Some("Done"),
    };
    let kept = !on_trial && view.is_some_and(|view| view.follows(kind));
    let action = |label: &'static str, key: &'static str| {
        float::key_cap_pressable(float::key_cap()).key(key).child(
            text(label)
                .font(fonts::sans(luma_ui::rpx(11.0), fonts::REGULAR))
                .color(ladder::foreground_alpha(0.70)),
        )
    };
    let actions = kept.then(|| {
        let mut actions = row().gap(4.0);
        if kind == SourceKind::Virtual {
            actions = actions.child(
                action("Change track", "library/source-change-track")
                    .on_press_tx(|s: &mut Luma, tx| {
                        super::navigation::route_to(s, Route::TrackBrowser, tx)
                    })
                    .agent_node(Role::Button, "Change track"),
            );
        }
        actions.child(
            action("Disconnect", "library/source-disconnect")
                .on_press_tx(disconnect_source)
                .agent_node(Role::Button, "Disconnect source"),
        )
    });
    ConnectLegend { keep, actions }
}

pub(super) fn connect_page(state: &AddTracks, kind: SourceKind, view: Option<&SourceView>) -> El {
    let status = view.map_or_else(|| Status::waiting(kind), |view| view.status(kind));
    let dot = el().size(8.0, 8.0).radius(4.0);
    let dot = if status.connected {
        dot.fill(ladder::primary())
    } else {
        dot.fill(ladder::primary()).cycle(motion::pulse(
            SEARCH_PULSE_MS as f32 / 1000.0,
            0.0,
            0.2,
            1.0,
        ))
    };
    let player = state.player;
    let step = |icon: IconName, to: u8, key: &'static str, label: &'static str| {
        let enabled = if to != player && PLAYERS.contains(&to) {
            Enabled::Yes
        } else {
            Enabled::No
        };
        El::from(
            luma_ui::icon_button(icon, enabled)
                .on_press_tx(move |s: &mut Luma, tx| set_source_player(s, to, tx)),
        )
        .key(key)
        .agent_node(Role::Button, label)
    };
    let player_number = (kind == SourceKind::ProDjLink).then(|| {
        row()
            .mt(8.0)
            .items_center()
            .gap(4.0)
            .child(
                el().mr(6.0).child(
                    text("Player")
                        .font(fonts::sans(12.0, fonts::REGULAR))
                        .color(ladder::muted_foreground()),
                ),
            )
            .child(step(
                IconName::Minus,
                player.saturating_sub(1),
                "library/source-player-down",
                "Lower player number",
            ))
            .child(
                row()
                    .w(18.0)
                    .justify_center()
                    .child(
                        text(player.to_string())
                            .font(fonts::mono(12.0, fonts::REGULAR))
                            .color(ladder::foreground()),
                    )
                    .agent_node(Role::Text, format!("Player number {player}")),
            )
            .child(step(
                IconName::Plus,
                player.saturating_add(1),
                "library/source-player-up",
                "Raise player number",
            ))
    });
    col()
        .key(SUBMIT_KEY)
        .focusable(true)
        .w_full()
        .h_full()
        .items_center()
        .justify_center()
        .px(48.0)
        .child(dot)
        .child(
            el().mt(14.0)
                .child(
                    text(status.headline.clone())
                        .font(fonts::sans(16.0, fonts::MEDIUM))
                        .color(ladder::foreground()),
                )
                .agent_node(Role::Text, format!("Source status: {}", status.headline)),
        )
        .child(
            el().mt(6.0).max_w(420.0).child(
                text(status.line)
                    .font(fonts::sans(12.5, fonts::REGULAR).lh(19.0))
                    .color(ladder::muted_foreground())
                    .align(rune::Align::Center),
            ),
        )
        .children(player_number)
}
