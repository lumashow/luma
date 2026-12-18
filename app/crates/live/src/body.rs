use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::{Duration, Instant};

use luma_lib::controls::perform::{self as names, Part, PartKind};
use luma_lib::controls::{Control, Look, Played, UNSET_COLOR, UNTAPPED_BPM};
use luma_lib::dispatch::handlers::inputs::{Address, Binding, ControllerState, InputState, Mode};
use luma_lib::host_audio::HostAudioSnapshot;
use luma_lib::models::beat_grid::BeatGrid;
use luma_lib::models::groups::FixtureGroup;
use luma_lib::models::perform::{
    Cell, CellContent, DeckMatch, LayoutPage, LightStyle, ListValue, PerformClock, PerformDeck,
    PerformLayout, PerformPattern, PerformSource, PerformState,
};
use luma_lib::services::groups::GroupNames;
use luma_patterns::press::Button;
use luma_ui::ladder;
use rune::Color;

use crate::deck_strip::{self, ClipSpan, GridKey, StripFn, WaveKey, WaveState};
use crate::pattern_sheet::PatternSheet;
use crate::surface::{Surface, View};
use crate::ticker::Ticks;

/// How long a value moved here wins over what a poll read, so a read that
/// left before the move cannot pull it back.
pub const HELD_FOR: Duration = Duration::from_millis(400);

pub struct Perform {
    pub venue_id: String,
    pub follow: Option<PerformState>,
    pub inputs: Option<InputState>,
    /// The top first.
    pub patterns: Option<Vec<PerformPattern>>,
    pub layout: Option<PerformLayout>,
    /// Bumped by every edit made here, to the set and to the layout. A read
    /// that left before an edit would put back what the edit replaced, so it
    /// lands only if nothing was edited since it left.
    pub edits: u64,
    /// A color dragged in Setup waits out its debounce before the layout
    /// holding it is saved: what a quit must save sooner.
    pub color_owed: bool,
    /// The bank's count of sets installed, as of the last poll: when it
    /// moves, the set as stored may have changed, and is read again.
    pub installs: u64,
    pub controls: Vec<Control>,
    pub groups: Vec<FixtureGroup>,
    pub surface: Surface,
    pub pattern_sheet: Option<PatternSheet>,
    /// Values moved here, and when, so a stale read does not snap them back.
    pub held: HashMap<String, (f64, Instant)>,
    /// The button the pointer holds down, so only its own release lets go.
    pub pressed: Option<String>,
    /// Presses and releases waiting on the one in flight: two library calls
    /// race on the runtime, and a release that lands first leaves the button
    /// held.
    pub presses: std::collections::VecDeque<(String, PartKind, bool)>,
    pub pressing: bool,
    /// The control a Learn click waits to bind, and the poll it began at:
    /// a read that left before then cannot say it ended.
    pub learning: Option<String>,
    pub learning_since: u64,
    pub value: Option<ValueEditor>,
    pub group_menu: bool,
    /// The light model's choices, from the deck panel's source bar, are open.
    pub light_menu: bool,
    pub style_pick: StylePick,
    pub waves: HashMap<WaveKey, WaveState>,
    /// Each deck's GPU waveform strip, by deck id, made the first time its
    /// wave is on the GPU and kept across frames.
    pub wave_strips: RefCell<HashMap<u8, StripFn>>,
    pub grids: HashMap<GridKey, Option<Rc<BeatGrid>>>,
    /// By track id.
    pub clips: HashMap<String, Option<Rc<Vec<ClipSpan>>>>,
    pub polled_at: Instant,
    pub player: Option<HostAudioSnapshot>,
    /// The source just clicked, shown until a read reports it (or the request
    /// fails), so a poll already in flight cannot flip the chooser back.
    pub choosing: Option<Option<PerformSource>>,
    pub away: Option<Option<PerformSource>>,
    /// Seconds of track across the decks' waveforms.
    pub deck_span: f64,
    pub polls: u64,
    /// What the screen shows of the last poll, less what moves between polls:
    /// a poll that leaves it alone redraws nothing.
    pub shown: u64,
    pub stale: bool,
    pub ticks: Ticks,
}

pub struct ValueEditor {
    pub cell: String,
    pub index: usize,
    pub picker: Option<luma_ui::arg::color::ColorArgEditor>,
}

/// The light style picked here, which what was polled may not show yet.
#[derive(Clone, Debug)]
pub enum StylePick {
    /// What was polled is what is shown.
    Polled,
    /// A pick is on its way to the library; `newest` goes after it.
    Sending { newest: Option<LightStyle> },
    /// The library has `style`, shown for [`HELD_FOR`] from `at`.
    Held {
        style: Option<LightStyle>,
        at: Instant,
    },
}

impl Perform {
    pub fn new(venue_id: String, rev: rune::LiveRev) -> Self {
        Self {
            venue_id,
            follow: None,
            inputs: None,
            patterns: None,
            layout: None,
            edits: 0,
            color_owed: false,
            installs: 0,
            controls: Vec::new(),
            groups: Vec::new(),
            surface: Surface::default(),
            pattern_sheet: None,
            held: HashMap::new(),
            pressed: None,
            presses: std::collections::VecDeque::new(),
            pressing: false,
            learning: None,
            learning_since: 0,
            value: None,
            group_menu: false,
            light_menu: false,
            style_pick: StylePick::Polled,
            waves: HashMap::new(),
            wave_strips: RefCell::default(),
            grids: HashMap::new(),
            clips: HashMap::new(),
            polled_at: Instant::now(),
            player: None,
            choosing: None,
            away: None,
            deck_span: deck_strip::DEFAULT_SPAN,
            polls: 0,
            shown: 0,
            stale: false,
            ticks: Ticks::new(rev),
        }
    }

    pub fn sync_deck_views(&mut self) -> (Vec<WaveKey>, Vec<GridKey>, Vec<String>) {
        let decks = || self.follow.iter().flat_map(|follow| follow.decks.iter());
        let waves: HashSet<WaveKey> = decks().filter_map(deck_strip::wave_key).collect();
        let grids: HashSet<GridKey> = decks().filter_map(deck_strip::grid_key).collect();
        let scored: HashSet<String> = decks().filter_map(scored_track).collect();
        self.waves.retain(|key, _| waves.contains(key));
        self.grids.retain(|key, _| grids.contains(key));
        self.clips.retain(|track, _| scored.contains(track));
        let new_waves: Vec<WaveKey> = waves
            .into_iter()
            .filter(|key| !self.waves.contains_key(key))
            .collect();
        let new_grids: Vec<GridKey> = grids
            .into_iter()
            .filter(|key| !self.grids.contains_key(key))
            .collect();
        let new_clips: Vec<String> = scored
            .into_iter()
            .filter(|track| !self.clips.contains_key(track))
            .collect();
        for key in &new_waves {
            self.waves.insert(key.clone(), WaveState::Loading);
        }
        for key in &new_grids {
            self.grids.insert(key.clone(), None);
        }
        for track in &new_clips {
            self.clips.insert(track.clone(), None);
        }
        (new_waves, new_grids, new_clips)
    }

    /// `strip` makes a GPU waveform strip, while a stage can draw one.
    pub fn track_view(
        &self,
        deck: &PerformDeck,
        strip: Option<fn() -> StripFn>,
    ) -> deck_strip::TrackView {
        let state = deck_strip::wave_key(deck).and_then(|key| self.waves.get(&key));
        let wave = match state {
            Some(WaveState::Ready(wave)) => Some(wave.clone()),
            _ => None,
        };
        let strip = strip
            .filter(|_| wave.as_ref().is_some_and(|wave| wave.gpu.is_some()))
            .map(|make| {
                self.wave_strips
                    .borrow_mut()
                    .entry(deck.id)
                    .or_insert_with(make)
                    .clone()
            });
        deck_strip::TrackView {
            strip,
            wave,
            loading: matches!(state, Some(WaveState::Loading)),
            beats: deck_strip::grid_key(deck)
                .and_then(|key| self.grids.get(&key).cloned().flatten()),
            clips: scored_track(deck).and_then(|track| self.clips.get(&track).cloned().flatten()),
        }
    }

    pub fn value(&self, name: &str, rest: f64) -> f64 {
        if let Some(button) = self.button(name) {
            return button.value(self.bpm());
        }
        match self.held.get(name) {
            Some((value, at)) if at.elapsed() < HELD_FOR => *value,
            _ => self
                .follow
                .as_ref()
                .and_then(|follow| follow.bank.controls.get(name).copied())
                .unwrap_or(rest),
        }
    }

    /// The style light is made in, or `None` where that is left to the model.
    pub fn light_style(&self) -> Option<&LightStyle> {
        match &self.style_pick {
            StylePick::Sending { newest } => newest.as_ref(),
            StylePick::Held { style, at } if at.elapsed() < HELD_FOR => style.as_ref(),
            _ => self.follow.as_ref()?.light_models.as_ref()?.style.as_ref(),
        }
    }

    pub fn color(&self, name: &str) -> [f64; 3] {
        self.follow
            .as_ref()
            .and_then(|follow| follow.bank.colors.get(name))
            .map_or(UNSET_COLOR, |color| {
                color
                    .later(self.polled_at.elapsed().as_secs_f64())
                    .value(self.bpm())
            })
    }

    pub fn look(&self, name: &str) -> Option<&Look> {
        self.follow.as_ref()?.bank.surface.get(name)
    }

    pub fn value_on(&self, cell: &Cell) -> Option<usize> {
        let CellContent::List { values, .. } = &cell.content else {
            return None;
        };
        (0..values.len()).find(|index| {
            self.look(&names::value(&cell.id, *index))
                .is_some_and(|look| look.on)
        })
    }

    fn button(&self, name: &str) -> Option<Button> {
        let button = self.follow.as_ref()?.bank.buttons.get(name)?;
        Some(button.later(self.polled_at.elapsed().as_secs_f64()))
    }

    pub fn bpm(&self) -> f64 {
        self.tempo().map_or(UNTAPPED_BPM, |(bpm, _)| bpm)
    }

    pub fn pad(&self, id: &str) -> Option<String> {
        names::pad(self.pattern(id)?)
    }

    pub fn effect(&self, id: &str) -> Option<&Played> {
        self.follow.as_ref()?.bank.effects.get(id)
    }

    pub fn group_name(&self, group: &str) -> String {
        match GroupNames::of_rows(&self.groups).name(group) {
            Some(name) => group_label(name),
            None => "Deleted group".into(),
        }
    }

    pub fn selection_name(&self, selection: &luma_patterns::Selection) -> String {
        match selection {
            luma_patterns::Selection::All => self.group_name(luma_lib::controls::ALL),
            luma_patterns::Selection::Groups(groups) if groups.is_empty() => "Nothing".into(),
            luma_patterns::Selection::Groups(groups) => groups
                .iter()
                .map(|group| self.group_name(group))
                .collect::<Vec<_>>()
                .join(" + "),
        }
    }

    pub fn base(&self, group: &str) -> Option<[f64; 3]> {
        self.follow.as_ref()?.bank.base.get(group).copied()
    }

    pub fn pattern(&self, id: &str) -> Option<&PerformPattern> {
        self.patterns
            .as_ref()?
            .iter()
            .find(|pattern| pattern.id == id)
    }

    pub fn controller(&self, id: &str) -> Option<&ControllerState> {
        self.inputs
            .as_ref()?
            .controllers
            .iter()
            .find(|controller| controller.id == id)
    }

    pub fn page(&self) -> Option<&LayoutPage> {
        self.surface.page(self.layout.as_ref()?)
    }

    pub fn cell(&self, id: &str) -> Option<&Cell> {
        self.page()?.cells.iter().find(|cell| cell.id == id)
    }

    pub fn selected_cell(&self) -> Option<&Cell> {
        self.cell(self.surface.selected.as_deref()?)
    }

    pub fn bindings<'a>(&'a self, control: &'a str) -> impl Iterator<Item = &'a Binding> + 'a {
        self.inputs
            .iter()
            .flat_map(|inputs| inputs.bindings.iter())
            .filter(move |binding| binding.control == control)
    }

    pub fn title(&self, cell: &Cell) -> String {
        match &cell.content {
            CellContent::Pattern { pattern_id } => self
                .pattern(pattern_id)
                .map_or_else(|| "Deleted pattern".into(), |pattern| pattern.name.clone()),
            CellContent::Master => "Master".into(),
            CellContent::Tap => "Tap".into(),
            CellContent::Select => "Select".into(),
            CellContent::Clear => "Clear".into(),
            CellContent::Fader { label, .. } if label.is_empty() => "Fader".into(),
            CellContent::List { label, .. } if label.is_empty() => match cell.content.colors() {
                true => "Colors".into(),
                false => "Numbers".into(),
            },
            CellContent::Group { label, group } if label.is_empty() => self.group_name(group),
            CellContent::Fader { label, .. }
            | CellContent::List { label, .. }
            | CellContent::Group { label, .. } => label.clone(),
        }
    }

    pub fn tint(&self, cell: &Cell) -> Color {
        let quiet = ladder::foreground_alpha(0.8);
        match &cell.content {
            CellContent::Pattern { pattern_id } => self
                .pad(pattern_id)
                .and_then(|pad| self.look(&pad))
                .map_or_else(|| ladder::pattern(pattern_id), |look| paint(look.color)),
            CellContent::Fader { .. } => ladder::accent(),
            CellContent::List { values, .. } => {
                match self.value_on(cell).and_then(|on| values.get(on)) {
                    Some(ListValue::Color(rgb)) => paint(*rgb),
                    _ => ladder::accent(),
                }
            }
            CellContent::Group { group, .. } => self.base(group).map_or(quiet, paint),
            CellContent::Master | CellContent::Tap | CellContent::Select | CellContent::Clear => {
                quiet
            }
        }
    }

    pub fn parts(&self, cell: &Cell) -> Vec<Part> {
        names::parts(cell, self.patterns.as_deref().unwrap_or_default())
            .into_iter()
            .map(|part| match part.label.is_empty() {
                true => Part {
                    label: self.title(cell),
                    ..part
                },
                false => part,
            })
            .collect()
    }

    pub fn tempo(&self) -> Option<(f64, Option<f64>)> {
        let follow = self.follow.as_ref()?;
        match follow.clock.as_ref()? {
            PerformClock::Tap(tempo) => Some((
                tempo.bpm,
                Some(tempo.beat + self.polled_at.elapsed().as_secs_f64() * tempo.bpm / 60.),
            )),
            PerformClock::Deck { deck } => follow
                .decks
                .iter()
                .find(|one| one.id == *deck)
                .map(|one| (one.bpm, None)),
        }
    }

    pub fn agent_context(&self) -> luma_lib::agent::PerformView {
        luma_lib::agent::PerformView::capture(
            self.surface.view == View::Setup,
            self.layout.as_ref(),
            self.surface.page,
            self.surface.selected.as_deref(),
            self.patterns.as_deref().unwrap_or_default(),
            &self.groups,
            self.follow.as_ref(),
        )
    }

    pub fn source(&self) -> Option<&PerformSource> {
        match &self.choosing {
            Some(choice) => choice.as_ref(),
            None => self
                .follow
                .as_ref()
                .and_then(|follow| follow.source.as_ref()),
        }
    }
}

/// A deck lit by the light model has no clips.
pub fn scored_track(deck: &PerformDeck) -> Option<String> {
    match &deck.track {
        DeckMatch::Matched {
            track_id,
            has_score: true,
            ..
        } => Some(track_id.clone()),
        _ => None,
    }
}

/// A light color (linear Rec. 2020) as the screen shows it.
pub fn paint(rgb: [f64; 3]) -> Color {
    luma_ui::arg::color::Light::opaque(rgb).display()
}

pub fn hex(rgb: [f64; 3]) -> String {
    luma_ui::arg::color::Hex::of_light(rgb.map(|c| c as f32)).to_string()
}

pub fn group_label(name: &str) -> String {
    let words = name.replace('_', " ");
    let mut chars = words.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

pub fn next_mode(mode: Mode) -> Mode {
    match mode {
        Mode::Fader => Mode::Momentary,
        Mode::Momentary => Mode::Toggle,
        Mode::Toggle => Mode::Fader,
    }
}

pub fn mode_word(mode: Mode) -> &'static str {
    match mode {
        Mode::Fader => "Fader",
        Mode::Momentary => "Hold",
        Mode::Toggle => "Latching",
    }
}

pub fn address_label(address: &Address) -> String {
    match address {
        Address::MidiCc { channel, number } => format!("CC {number} · ch {}", channel + 1),
        Address::MidiNote { channel, number } => format!("Note {number} · ch {}", channel + 1),
        Address::Osc { address, arg: 0 } => address.clone(),
        Address::Osc { address, arg } => format!("{address} {arg}"),
    }
}

pub fn address_badge(address: &Address) -> String {
    match address {
        Address::MidiCc { number, .. } => format!("CC{number}"),
        Address::MidiNote { number, .. } => format!("N{number}"),
        Address::Osc { .. } => "OSC".into(),
    }
}

pub fn same_source(a: Option<&PerformSource>, b: Option<&PerformSource>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => std::mem::discriminant(a) == std::mem::discriminant(b),
        _ => false,
    }
}

pub fn source_name(source: &PerformSource) -> &'static str {
    match source {
        PerformSource::RkbxLink { .. } => "Rekordbox",
        PerformSource::ProDjLink { .. } => "Pro DJ Link",
        PerformSource::StageLinq => "StageLinQ",
        PerformSource::Virtual => "Virtual",
    }
}
