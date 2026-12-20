//! Nothing on the page has a mode that changes what a click on a fixture
//! means.
//!
//! The page never picks a free slot, never widens a footprint, never decides
//! a mode's channel count. It shows refusals — that is its half of the
//! contract, and it is why [`Refusal`] is a first-class piece of state rather
//! than a toast.

use std::collections::HashSet;
use std::rc::Rc;

use luma_core::library::Patch as PatchData;
use luma_core::shell::Confirm;
use luma_core::{Event, LibraryError, Luma};
use luma_lib::models::fixtures::PatchedFixture;
use luma_lib::models::patch::{DmxRoute, OutputDevice, OutputPort};
use luma_scene::patch::{BlockId, Footprint};
use luma_ui::Borders as _;
use luma_ui::arg::number::DraftedNumber;
use luma_ui::node::{AgentNode as _, Role};
use luma_ui::text_input::TextInput;
use luma_ui::{fonts, ladder, rpx};
use rune::{Cx, El, Tx, col, el, row, text};

use crate::{StageElements, page_mut, rig, rig_ref};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum View {
    Fixtures,
    Stage,
}

impl View {
    pub fn label(self) -> &'static str {
        match self {
            View::Fixtures => "Fixtures",
            View::Stage => "Stage",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) enum RightPane {
    #[default]
    Groups,
    Patch,
}

impl RightPane {
    fn label(self) -> &'static str {
        match self {
            Self::Groups => "Groups",
            Self::Patch => "Patch",
        }
    }
}

/// A closed list because it is also the list of things this page may write:
/// three of them are patch facts, and there is deliberately no fourth that is
/// a position.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Column {
    Label,
    /// Of the DMX break with this number.
    Universe(u32),
    Address(u32),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Pick {
    Only,
    Toggle,
    Through,
}

pub(crate) struct Editing {
    pub(crate) fixture: String,
    pub(crate) column: Column,
    /// A commit that matches it is not a rename, which is what makes "commit
    /// on the way out" free of writes nobody asked for.
    opened_on: String,
}

/// Held rather than shown and forgotten: the stored value did not change, so
/// the row must not move, and the sentence explaining why has to outlive the
/// keystroke that caused it.
pub(crate) struct Refusal {
    pub(crate) fixture: String,
    pub(crate) message: String,
}

/// Scoped to one load because a notice is about an *act*: it survives the
/// reload its own act asked for and nothing after it. The next change to the
/// data is a different story, and a stale line under the title would be
/// claiming to describe it.
pub(crate) struct Notice {
    pub(crate) message: String,
    until: u64,
}

pub(crate) struct StripDrag {
    pub(crate) block: BlockId,
    /// Zero-based channel of the block the press landed on, so the block
    /// lands where the pointer says rather than one edge of it.
    pub(crate) grabbed_channel: u16,
    pub(crate) target: StripTarget,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum StripTarget {
    /// Universe and channel under the pointer, or outside the visible grids.
    Over(Option<(u16, u16)>),
    /// Released on a cell and waiting for the rows that show the write.
    Pending(u16, u16),
}

#[derive(Clone, Debug)]
pub(crate) struct DraggedFixtures {
    pub(crate) venue_id: String,
    /// Member specs: `"fixtureId"` for a whole fixture, or `"fixtureId:headIndex"` for a cell.
    pub(crate) members: Vec<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct CellInfo {
    pub(crate) index: i64,
    pub(crate) label: String,
    pub(crate) kind: String,
}

pub(crate) struct Patch {
    pub(crate) venue_id: String,
    pub(crate) venue_name: String,
    pub(crate) naming: Option<crate::groups::Naming>,
    pub(crate) group_refusal: Option<String>,
    pub(crate) group_busy: bool,
    /// A group's menu, and the point it hangs from.
    pub(crate) group_menu: Option<(String, (f32, f32))>,
    pub(crate) data: Option<PatchData>,
    /// The cause is in the log.
    pub(crate) load_failed: bool,

    pub(crate) view: View,
    pub(crate) right_pane: RightPane,
    /// The patch grid's zoom, as an index into [`GRID_COLUMNS`].
    pub(crate) grid_zoom: usize,
    pub(crate) drag: Option<StripDrag>,
    pub(crate) dragging_fixtures: bool,
    pub(crate) drag_over_group: Option<String>,
    /// Why the last drop was refused, and the universe it was dropped in.
    pub(crate) strip_refusal: Option<(u16, String)>,

    /// Which universe row has its device menu open.
    pub(crate) bind_menu: Option<i64>,
    /// Which discovered node port has its universe picker open: `(device_id, port)`.
    pub(crate) device_menu: Option<(String, i64)>,

    pub(crate) selected: HashSet<String>,
    /// Per-cell selections `(fixture_id, head_index)` when choosing specific cells.
    pub(crate) selected_heads: HashSet<(String, i64)>,
    /// Multi-cell fixtures currently expanded in the Fixtures list.
    pub(crate) expanded: HashSet<String>,
    /// The group tile that was clicked, so overlapping groups with the same
    /// fixtures (like `strobes` vs `white bars`) don't all light up together.
    pub(crate) active_group: Option<String>,
    /// The row a shift-click runs from: the last one clicked on its own.
    pub(crate) anchor: Option<String>,
    pub(crate) editing: Option<Editing>,
    pub(crate) field: TextInput,
    pub(crate) number: Option<DraftedNumber>,
    pub(crate) name_field: TextInput,
    pub(crate) refusal: Option<Refusal>,
    pub(crate) lasers: crate::lasers::State,
    pub(crate) hue: crate::hue::State,
    pub(crate) menu: Option<(String, (f32, f32))>,
    pub(crate) mode_menu: Option<(String, (f32, f32))>,
    pub(crate) notice: Option<Notice>,
    generation: u64,
}

impl Patch {
    pub(crate) fn loading(venue_id: String) -> Self {
        Self {
            venue_id,
            venue_name: String::new(),
            naming: None,
            group_refusal: None,
            group_busy: false,
            group_menu: None,
            data: None,
            load_failed: false,
            view: View::Fixtures,
            right_pane: RightPane::Groups,
            grid_zoom: 1,
            drag: None,
            dragging_fixtures: false,
            drag_over_group: None,
            strip_refusal: None,
            bind_menu: None,
            device_menu: None,
            selected: HashSet::new(),
            selected_heads: HashSet::new(),
            expanded: HashSet::new(),
            active_group: None,
            anchor: None,
            editing: None,
            field: TextInput::search("Label"),
            number: None,
            name_field: TextInput::search("Group name"),
            refusal: None,
            lasers: crate::lasers::State::default(),
            hue: crate::hue::State::default(),
            menu: None,
            mode_menu: None,
            notice: None,
            generation: 0,
        }
    }

    pub(crate) fn views(&self) -> Vec<View> {
        vec![View::Fixtures, View::Stage]
    }

    /// What is addressed in `universe`, down its channels. A light with
    /// several DMX breaks there is in it once for each.
    pub(crate) fn blocks_in(&self, universe: u16) -> Vec<(&PatchedFixture, BlockId, Footprint)> {
        let mut blocks: Vec<_> = self
            .rows()
            .iter()
            .flat_map(|row| row.patch.blocks().iter().map(move |block| (row, block)))
            .filter(|(_, (_, at))| at.universe() == universe)
            .map(|(row, (dmx_break, at))| (row, BlockId::new(&row.id, *dmx_break), *at))
            .collect();
        blocks.sort_by_key(|(_, _, at)| *at);
        blocks
    }

    pub(crate) fn footprint(&self, block: &BlockId) -> Option<Footprint> {
        let mut blocks = self.row(&block.fixture)?.patch.blocks().iter();
        let (_, at) = blocks.find(|(dmx_break, _)| *dmx_break == block.dmx_break)?;
        Some(*at)
    }

    /// The lights DMX could drive: those in the patch and those nobody has
    /// patched. A laser projector is neither.
    pub(crate) fn dmx(&self) -> impl Iterator<Item = &PatchedFixture> {
        self.rows()
            .iter()
            .filter(|row| row.patch != luma_lib::models::fixtures::Patch::NotDmx)
    }

    pub(crate) fn rows(&self) -> &[PatchedFixture] {
        self.data.as_ref().map_or(&[], |data| &data.fixtures)
    }

    pub(crate) fn row(&self, id: &str) -> Option<&PatchedFixture> {
        self.rows().iter().find(|row| row.id == id)
    }

    /// Each mode's name, width, and whether Luma can light the fixture in it.
    pub(crate) fn modes(&self, row: &PatchedFixture) -> Vec<(String, usize, bool)> {
        self.data
            .as_ref()
            .and_then(|data| data.definitions.get(&row.fixture_path))
            .map(|def| {
                def.modes
                    .iter()
                    .map(|mode| {
                        let supported = def.supports_mode(&mode.name);
                        (mode.name.clone(), mode.channels.len(), supported)
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    pub(crate) fn supported(&self, row: &PatchedFixture) -> bool {
        self.data
            .as_ref()
            .and_then(|data| data.definitions.get(&row.fixture_path))
            .is_none_or(|def| def.supports_mode(&row.mode_name))
    }

    pub(crate) fn grid_columns(&self) -> i64 {
        GRID_COLUMNS[self.grid_zoom.min(GRID_COLUMNS.len() - 1)]
    }

    pub(crate) fn selected_in_order(&self) -> Vec<String> {
        self.rows()
            .iter()
            .filter(|row| self.selected.contains(&row.id))
            .map(|row| row.id.clone())
            .collect()
    }

    pub(crate) fn has_selection(&self) -> bool {
        !self.selected.is_empty() || !self.selected_heads.is_empty()
    }

    pub(crate) fn selection_count(&self) -> usize {
        self.selected.len() + self.selected_heads.len()
    }

    /// Member specs for group writes: `"fixtureId"` for whole fixtures and
    /// `"fixtureId:headIndex"` for individual cells.
    pub(crate) fn selected_member_specs(&self) -> Vec<String> {
        let mut out = self.selected_in_order();
        for row in self.rows() {
            if self.selected.contains(&row.id) {
                continue;
            }
            let mut heads: Vec<i64> = self
                .selected_heads
                .iter()
                .filter(|(fid, _)| fid == &row.id)
                .map(|(_, h)| *h)
                .collect();
            heads.sort_unstable();
            for h in heads {
                out.push(format!("{}:{h}", row.id));
            }
        }
        out
    }

    /// Distinct fixture IDs touched by either whole-fixture or per-cell selection.
    pub(crate) fn selected_stage_fixtures(&self) -> Vec<String> {
        self.rows()
            .iter()
            .filter(|row| {
                self.selected.contains(&row.id)
                    || self.selected_heads.iter().any(|(fid, _)| fid == &row.id)
            })
            .map(|row| row.id.clone())
            .collect()
    }

    /// Derive human-readable cell labels and cell kinds (e.g. `RGB`, `White`)
    /// from the fixture definition's active mode heads.
    pub(crate) fn fixture_cells(&self, fixture: &PatchedFixture) -> Vec<CellInfo> {
        let Some(def) = self
            .data
            .as_ref()
            .and_then(|d| d.definitions.get(&fixture.fixture_path))
        else {
            return Vec::new();
        };
        let Some(mode) = def.modes.iter().find(|m| m.name == fixture.mode_name) else {
            return Vec::new();
        };
        if mode.heads.len() <= 1 {
            return Vec::new();
        }
        let mut kind_counts: std::collections::HashMap<String, usize> =
            std::collections::HashMap::new();
        mode.heads
            .iter()
            .enumerate()
            .map(|(i, head)| {
                let mut has_rgb = false;
                let mut has_white = false;
                let mut has_amber = false;
                let mut has_uv = false;
                let mut has_strobe = false;
                for &ch_num in &head.channels {
                    let Some(ch) = mode.channels.iter().find(|c| c.number == ch_num) else {
                        continue;
                    };
                    let lower = ch.name.to_lowercase();
                    if lower.contains("red") || lower.contains("green") || lower.contains("blue") {
                        has_rgb = true;
                    }
                    if lower.contains("white") || lower.contains("cw") || lower.contains("ww") {
                        has_white = true;
                    }
                    if lower.contains("amber") {
                        has_amber = true;
                    }
                    if lower.contains("uv") {
                        has_uv = true;
                    }
                    if lower.contains("strobe") || lower.contains("flash") {
                        has_strobe = true;
                    }
                }
                let kind = if has_rgb && has_white {
                    "RGBW"
                } else if has_rgb {
                    "RGB"
                } else if has_white {
                    "White"
                } else if has_amber {
                    "Amber"
                } else if has_uv {
                    "UV"
                } else if has_strobe {
                    "Strobe"
                } else {
                    "Cell"
                }
                .to_string();
                let n = kind_counts.entry(kind.clone()).or_insert(0);
                *n += 1;
                CellInfo {
                    index: i as i64,
                    label: format!("{kind} {n}"),
                    kind,
                }
            })
            .collect()
    }

    fn clear_edit(&mut self) {
        self.editing = None;
        self.number = None;
    }

    /// An edit to a cell is about its row, so a row outside the selection
    /// becomes it. A row already in a larger selection leaves it alone.
    fn select_edited(&mut self, fixture: &str) {
        if !self.selected.contains(fixture) {
            self.selected.clear();
            self.selected.insert(fixture.to_string());
            self.anchor = Some(fixture.to_string());
        }
    }

    /// `reload` bumps the generation immediately after, which is the
    /// load the notice is allowed to survive.
    pub(crate) fn say(&mut self, message: impl Into<String>) {
        self.notice = Some(Notice {
            message: message.into(),
            until: self.generation + 1,
        });
    }

    fn landed(&mut self, data: Result<PatchData, LibraryError>) {
        // A load the notice did not ask for: whatever it says happened is not
        // what these rows are.
        if self
            .notice
            .as_ref()
            .is_some_and(|n| n.until < self.generation)
        {
            self.notice = None;
        }
        match data {
            Ok(mut data) => {
                // A rental sheet reads down the patch, not down a table of
                // row ids: `get_patched_fixtures` orders by primary key, which
                // is a uuid and therefore an arbitrary order that changes as
                // fixtures are added. Sorting here is presentation — the stored
                // order is nobody's business.
                // Lights that are not in the patch come after it.
                data.fixtures.sort_by_cached_key(|row| {
                    (
                        row.patch.blocks().is_empty(),
                        row.patch.blocks().first().map(|(_, at)| *at),
                        row.id.clone(),
                    )
                });
                if self
                    .drag
                    .as_ref()
                    .is_some_and(|drag| matches!(drag.target, StripTarget::Pending(..)))
                {
                    self.drag = None;
                }
                self.selected
                    .retain(|id| data.fixtures.iter().any(|f| &f.id == id));
                self.selected_heads
                    .retain(|(id, _)| data.fixtures.iter().any(|f| &f.id == id));
                self.expanded
                    .retain(|id| data.fixtures.iter().any(|f| &f.id == id));
                if self
                    .active_group
                    .as_ref()
                    .is_some_and(|gid| !data.groups.iter().any(|g| &g.id == gid))
                {
                    self.active_group = None;
                }
                if self
                    .anchor
                    .as_ref()
                    .is_some_and(|anchor| !data.fixtures.iter().any(|f| &f.id == anchor))
                {
                    self.anchor = None;
                }
                self.data = Some(data);
                self.load_failed = false;
            }
            Err(error) => {
                log::warn!("could not read the patch of {}: {error}", self.venue_id);
                self.load_failed = true;
            }
        }
    }
}

pub(crate) fn open(s: &mut Luma, venue: String) {
    if rig(s).pages.contains_key(&venue) {
        return;
    }
    rig(s)
        .pages
        .insert(venue.clone(), Patch::loading(venue.clone()));
    if let Some(name) = rig(s).names.get(&venue).cloned()
        && let Some(page) = page_mut(s, &venue)
    {
        page.venue_name = name;
    }
    reload(s, venue);
}

/// Every write ends here rather than patching the row it changed in place.
/// A local edit is a guess at what the allocator did, and the one case that
/// matters — a mode change the allocator answered by *moving* the fixture —
/// is exactly the case a guess gets wrong.
pub(crate) fn reload(s: &mut Luma, venue: String) {
    let Some(page) = page_mut(s, &venue) else {
        return;
    };
    page.generation += 1;
    let generation = page.generation;
    let data = s.library.patch_data(&venue);
    s.spawn(data, move |s, data, _| {
        let Some(page) = page_mut(s, &venue) else {
            return;
        };
        if page.generation != generation {
            return;
        }
        page.landed(data);
    });
}

pub(crate) fn on_event(s: &mut Luma, event: &Event, _tx: &mut Tx) {
    let Event::LightsSelected { venue, fixtures } = event else {
        return;
    };
    if let Some(page) = page_mut(s, venue) {
        let incoming: HashSet<String> = fixtures.iter().cloned().collect();
        if incoming
            != page
                .selected_stage_fixtures()
                .into_iter()
                .collect::<HashSet<_>>()
        {
            page.selected = incoming;
            page.selected_heads.clear();
            page.active_group = None;
        }
    }
}

pub(crate) fn highlight(s: &mut Luma, venue: &str, tx: &mut Tx) {
    let Some(page) = page_mut(s, venue) else {
        return;
    };
    let fixtures = page.selected_stage_fixtures();
    if let [only] = fixtures.as_slice() {
        crate::hue::point_out(s, venue, &only.clone());
    }
    s.emit(
        Event::LightsSelected {
            venue: venue.to_string(),
            fixtures,
        },
        tx,
    );
}

/// Any other edit in flight is dropped — one live field at a time, because
/// one caret is what a person has.
pub(crate) fn edit_cell(s: &mut Luma, venue: &str, fixture: &str, column: Column, tx: &mut Tx) {
    let Some(page) = page_mut(s, venue) else {
        return;
    };
    let Some(row) = page.row(fixture).cloned() else {
        return;
    };
    // A new edit on the refused row is the answer to the refusal.
    if page.refusal.as_ref().is_some_and(|r| r.fixture == fixture) {
        page.refusal = None;
    }
    page.select_edited(fixture);
    page.clear_edit();
    let name = row.label.clone().unwrap_or_else(|| row.model.clone());
    let focus = match column {
        Column::Label => {
            page.field.set_text(name.clone());
            page.editing = Some(Editing {
                fixture: fixture.to_string(),
                column,
                opened_on: name,
            });
            cell_key(fixture, column)
        }
        Column::Universe(dmx_break) | Column::Address(dmx_break) => {
            let Some(at) = page.footprint(&BlockId::new(fixture, dmx_break)) else {
                return;
            };
            let (value, max, suffix) = match column {
                Column::Universe(_) => (f64::from(at.universe()), 32767.0, "universe"),
                _ => (f64::from(at.address()), 512.0, "address"),
            };
            let id = format!("{} {suffix}", crate::table::block_name(&row, dmx_break));
            page.number = Some(DraftedNumber::new(
                id.clone(),
                value,
                1.0,
                max,
                NUMBER_FIELD_WIDTH,
            ));
            page.editing = Some(Editing {
                fixture: fixture.to_string(),
                column,
                opened_on: value.to_string(),
            });
            format!("{id}:field")
        }
    };
    tx.focus(focus, false);
}

pub(crate) fn cell_key(fixture: &str, column: Column) -> String {
    match column {
        Column::Label => format!("rig/patch-label-{fixture}"),
        Column::Universe(dmx_break) => format!("rig/patch-universe-{dmx_break}-{fixture}"),
        Column::Address(dmx_break) => format!("rig/patch-address-{dmx_break}-{fixture}"),
    }
}

/// Idempotent on purpose: blur and `enter` are both commit points and a
/// person can hit both, so the second one has to be a no-op rather than a
/// second write of the same string.
pub(crate) fn commit_cell(s: &mut Luma, venue: &str, fixture: &str) {
    let Some(page) = page_mut(s, venue) else {
        return;
    };
    let Some(edit) = page
        .editing
        .as_ref()
        .filter(|edit| edit.fixture == fixture && edit.column == Column::Label)
    else {
        return;
    };
    let typed = page.field.text().trim().to_string();
    let unchanged = typed == edit.opened_on;
    page.clear_edit();
    if unchanged || typed.is_empty() {
        return;
    }
    let pending = s.library.rename_patched_fixture(venue, fixture, &typed);
    let venue = venue.to_string();
    s.spawn(pending, move |s, _, _| reload(s, venue));
}

pub(crate) fn commit_number(
    s: &mut Luma,
    venue_id: &str,
    fixture: &str,
    column: Column,
    value: f64,
) {
    let (Column::Universe(dmx_break) | Column::Address(dmx_break)) = column else {
        return;
    };
    let block = BlockId::new(fixture, dmx_break);
    let Some(at) = page_mut(s, venue_id).and_then(|page| page.footprint(&block)) else {
        return;
    };
    #[allow(clippy::cast_possible_truncation)]
    let typed = value.round() as i64;
    let (universe, address) = match column {
        Column::Universe(_) => (typed, i64::from(at.address())),
        _ => (i64::from(at.universe()), typed),
    };
    let venue = venue_id.to_string();
    let id = fixture.to_string();
    let pending = s
        .library
        .set_fixture_address(venue_id, &block, universe, address);
    s.spawn(pending, move |s, result, _| match result {
        Ok(()) => {
            if let Some(page) = page_mut(s, &venue) {
                page.clear_edit();
            }
            reload(s, venue);
        }
        Err(error) => {
            let Some(message) = refusal(&error) else {
                if let Some(page) = page_mut(s, &venue) {
                    page.clear_edit();
                }
                return s.report_failure("The address was not saved", error);
            };
            if let Some(page) = page_mut(s, &venue) {
                page.clear_edit();
                page.refusal = Some(Refusal {
                    fixture: id,
                    message,
                });
            }
            select_occupant(s, venue, universe, address);
        }
    });
}

/// Who holds the address comes from `universe_occupancy` — the one thing that
/// answers "what is at this address" — rather than from a scan of the rows
/// here, which would be the second occupancy rule this page exists not to
/// have. An address nothing holds simply selects nothing, so an
/// out-of-range refusal needs no branch of its own.
fn select_occupant(s: &mut Luma, venue_id: String, universe: i64, address: i64) {
    let (Ok(universe), Ok(address)) = (u16::try_from(universe), u16::try_from(address)) else {
        return;
    };
    let pending = s.library.universe_occupancy(&venue_id, universe);
    s.spawn(pending, move |s, cells, tx| {
        let occupant = cells
            .unwrap_or_default()
            .into_iter()
            .find(|cell| cell.address == address)
            .and_then(|cell| cell.fixture_id);
        if let (Some(occupant), Some(page)) = (occupant, page_mut(s, &venue_id)) {
            page.selected.clear();
            page.selected.insert(occupant);
            highlight(s, &venue_id, tx);
        }
    });
}

pub(crate) fn set_mode(
    s: &mut Luma,
    venue_id: String,
    fixture: String,
    mode: String,
    allow_move: bool,
) {
    let Some(page) = page_mut(s, &venue_id) else {
        return;
    };
    page.mode_menu = None;
    let name = page
        .row(&fixture)
        .and_then(|row| row.label.clone())
        .unwrap_or_else(|| fixture.clone());
    // A light addressed by DMX break is refused however far it may move.
    let can_move = page
        .row(&fixture)
        .is_some_and(|row| row.footprint().is_some());
    let pending = s
        .library
        .set_fixture_mode(&venue_id, &fixture, &mode, allow_move);
    s.spawn(pending, move |s, result, _| match result {
        Ok(_) => reload(s, venue_id),
        Err(error) if !allow_move && can_move && refusal(&error).is_some() => {
            // The refusal *is* the question: the width does not fit where it
            // stands, so ask before letting the allocator move it. Only an
            // addressing refusal asks it — offering to move a fixture because
            // the database was unreachable would be a question with no answer.
            let (venue, id, chosen) = (venue_id.clone(), fixture.clone(), mode.clone());
            s.ask(Confirm {
                title: format!("Move {name} to fit {mode}?"),
                body: refusal(&error).unwrap_or_default(),
                verb: "Repatch".into(),
                destructive: false,
                then: Rc::new(move |s, _| {
                    set_mode(s, venue.clone(), id.clone(), chosen.clone(), true);
                }),
            });
        }
        Err(error) => match refusal(&error) {
            Some(message) => {
                if let Some(page) = page_mut(s, &venue_id) {
                    page.refusal = Some(Refusal { fixture, message });
                }
            }
            None => s.report_failure("The mode was not changed", error),
        },
    });
}

pub(crate) fn set_pin(s: &mut Luma, venue_id: String, fixture: String, pinned: bool) {
    if let Some(page) = page_mut(s, &venue_id) {
        page.menu = None;
    }
    let pending = s.library.set_address_pinned(&venue_id, &fixture, pinned);
    s.spawn(pending, move |s, _, _| reload(s, venue_id));
}

pub(crate) fn remove_selection(s: &mut Luma, venue_id: String) {
    let Some(page) = page_mut(s, &venue_id) else {
        return;
    };
    page.menu = None;
    let ids = page.selected_in_order();
    if ids.is_empty() {
        return;
    }
    let count = ids.len();
    s.ask(Confirm {
        title: if count == 1 {
            "Remove this fixture?".into()
        } else {
            format!("Remove {count} fixtures?")
        },
        body: "Anything hanging from the selected fixtures will also be removed.".into(),
        verb: "Remove".into(),
        destructive: true,
        then: Rc::new(move |s, _| run_remove(s, venue_id.clone(), ids.clone())),
    });
}

fn run_remove(s: &mut Luma, venue_id: String, ids: Vec<String>) {
    let pending = s.library.remove_patched_fixtures(&venue_id, ids);
    s.spawn(pending, move |s, result, tx| {
        if let Err(error) = result {
            s.report_failure("The fixtures were not removed", error);
        }
        s.emit(Event::VenueWritten { venue: venue_id }, tx);
    });
}

/// Nothing a person typed or dragged is moved, so there is nothing to ask
/// first.
pub(crate) fn auto_patch(s: &mut Luma, venue_id: String) {
    let kept = page_mut(s, &venue_id).map_or(0, |page| {
        page.rows().iter().filter(|row| row.address_pinned).count()
    });
    let pending = s.library.auto_patch(&venue_id);
    s.spawn(pending, move |s, report, _| {
        let notice = match report {
            Ok(report) => {
                let mut line = format!("Auto patch moved {}", report.moved);
                if kept > 0 {
                    line.push_str(&format!(", kept {kept} hand-set"));
                }
                for note in &report.notes {
                    line.push_str(" · ");
                    line.push_str(&note.message);
                }
                line
            }
            Err(error) => {
                s.report_failure("Auto patch did not run", error);
                return reload(s, venue_id);
            }
        };
        if let Some(page) = page_mut(s, &venue_id) {
            page.say(notice);
        }
        reload(s, venue_id);
    });
}

pub(crate) fn pick(s: &mut Luma, venue_id: &str, fixture: String, pick: Pick, tx: &mut Tx) {
    if let Some(page) = page_mut(s, venue_id) {
        page.clear_edit();
        page.active_group = None;
        match pick {
            Pick::Only => {
                page.selected.clear();
                page.selected_heads.clear();
                page.selected.insert(fixture.clone());
                page.anchor = Some(fixture);
            }
            Pick::Toggle => {
                page.selected_heads.retain(|(fid, _)| fid != &fixture);
                if !page.selected.remove(&fixture) {
                    page.selected.insert(fixture.clone());
                }
                page.anchor = Some(fixture);
            }
            // The run is read down the table as it is drawn, from the
            // anchor, which stays where it was so a second shift-click
            // re-aims the same run.
            Pick::Through => {
                page.selected_heads.clear();
                let rows = page.rows();
                let end = rows.iter().position(|row| row.id == fixture);
                let start = page
                    .anchor
                    .as_ref()
                    .and_then(|anchor| rows.iter().position(|row| &row.id == anchor))
                    .or(end);
                if let (Some(start), Some(end)) = (start, end) {
                    let run: HashSet<String> = rows[start.min(end)..=start.max(end)]
                        .iter()
                        .map(|row| row.id.clone())
                        .collect();
                    page.selected = run;
                    if page.anchor.is_none() {
                        page.anchor = Some(fixture);
                    }
                }
            }
        }
    }
    highlight(s, venue_id, tx);
}

pub(crate) fn toggle_expand(s: &mut Luma, venue_id: &str, fixture_id: &str) {
    if let Some(page) = page_mut(s, venue_id)
        && !page.expanded.remove(fixture_id)
    {
        page.expanded.insert(fixture_id.to_string());
    }
}

pub(crate) fn pick_head(
    s: &mut Luma,
    venue_id: &str,
    fixture_id: String,
    head_index: i64,
    pick: Pick,
    tx: &mut Tx,
) {
    if let Some(page) = page_mut(s, venue_id) {
        page.clear_edit();
        page.active_group = None;
        match pick {
            Pick::Only => {
                page.selected.clear();
                page.selected_heads.clear();
                page.selected_heads.insert((fixture_id, head_index));
            }
            Pick::Toggle | Pick::Through => {
                page.selected.remove(&fixture_id);
                let key = (fixture_id, head_index);
                if !page.selected_heads.remove(&key) {
                    page.selected_heads.insert(key);
                }
            }
        }
    }
    highlight(s, venue_id, tx);
}

pub(crate) fn pick_heads_batch(
    s: &mut Luma,
    venue_id: &str,
    fixture_id: String,
    indices: Vec<i64>,
    extend: bool,
    tx: &mut Tx,
) {
    if let Some(page) = page_mut(s, venue_id) {
        page.clear_edit();
        page.active_group = None;
        if !extend {
            page.selected.clear();
            page.selected_heads.clear();
        } else {
            page.selected.remove(&fixture_id);
        }
        let all_present = indices
            .iter()
            .all(|&h| page.selected_heads.contains(&(fixture_id.clone(), h)));
        if extend && all_present {
            for h in indices {
                page.selected_heads.remove(&(fixture_id.clone(), h));
            }
        } else {
            for h in indices {
                page.selected_heads.insert((fixture_id.clone(), h));
            }
        }
    }
    highlight(s, venue_id, tx);
}

pub(crate) fn pick_of(tx: &Tx) -> Pick {
    let mods = tx.mods();
    if mods.shift {
        Pick::Through
    } else if mods.primary() {
        Pick::Toggle
    } else {
        Pick::Only
    }
}

pub(crate) fn open_menu(
    s: &mut Luma,
    venue_id: &str,
    fixture: String,
    at: (f32, f32),
    tx: &mut Tx,
) {
    if let Some(page) = page_mut(s, venue_id) {
        // Right-clicking outside the selection replaces it: a menu that
        // acted on rows the pointer was nowhere near is how people lose
        // fixtures.
        if !page.selected.contains(&fixture) {
            page.selected.clear();
            page.selected.insert(fixture.clone());
        }
        page.menu = Some((fixture, at));
    }
    highlight(s, venue_id, tx);
}

pub(crate) fn open_mode_menu(
    s: &mut Luma,
    venue_id: &str,
    fixture: String,
    at: (f32, f32),
    tx: &mut Tx,
) {
    if let Some(page) = page_mut(s, venue_id) {
        page.select_edited(&fixture);
        page.mode_menu = Some((fixture, at));
    }
    highlight(s, venue_id, tx);
}

pub(crate) fn close_menus(s: &mut Luma, venue_id: &str) {
    if let Some(page) = page_mut(s, venue_id) {
        page.menu = None;
        page.mode_menu = None;
        page.bind_menu = None;
        page.device_menu = None;
        page.group_menu = None;
    }
}

pub(crate) fn show_view(s: &mut Luma, venue_id: String, view: View) {
    if let Some(page) = page_mut(s, &venue_id) {
        page.view = view;
        page.clear_edit();
        page.drag = None;
        page.dragging_fixtures = false;
        page.drag_over_group = None;
        page.menu = None;
        page.mode_menu = None;
        page.bind_menu = None;
    }
}

pub(crate) fn show_right_pane(s: &mut Luma, venue_id: &str, pane: RightPane) {
    if let Some(page) = page_mut(s, venue_id) {
        page.right_pane = pane;
        page.clear_edit();
        page.drag = None;
        page.menu = None;
        page.mode_menu = None;
    }
}

pub(crate) fn clear_selection(s: &mut Luma, venue_id: &str, tx: &mut Tx) {
    let Some(page) = page_mut(s, venue_id) else {
        return;
    };
    if !page.has_selection() && page.anchor.is_none() && page.active_group.is_none() {
        return;
    }
    page.selected.clear();
    page.selected_heads.clear();
    page.anchor = None;
    page.active_group = None;
    highlight(s, venue_id, tx);
}

pub(crate) fn set_dragging_fixtures(s: &mut Luma, venue_id: &str, dragging: bool) {
    if let Some(page) = page_mut(s, venue_id) {
        page.dragging_fixtures = dragging;
        if !dragging {
            page.drag_over_group = None;
        }
    }
}

pub(crate) fn set_drag_over_group(s: &mut Luma, venue_id: &str, group_id: Option<String>) {
    if let Some(page) = page_mut(s, venue_id) {
        page.drag_over_group = group_id;
    }
}

pub(crate) fn zoom_grid(s: &mut Luma, venue_id: &str, closer: bool) {
    if let Some(page) = page_mut(s, venue_id) {
        page.grid_zoom = if closer {
            (page.grid_zoom + 1).min(GRID_COLUMNS.len() - 1)
        } else {
            page.grid_zoom.saturating_sub(1)
        };
        page.drag = None;
    }
}

pub(crate) fn grab_strip(
    s: &mut Luma,
    venue_id: &str,
    block: BlockId,
    universe: u16,
    address: u16,
    tx: &mut Tx,
) {
    let Some(page) = page_mut(s, venue_id) else {
        return;
    };
    page.strip_refusal = None;
    let Some(held) = page.footprint(&block) else {
        return;
    };
    let grabbed_channel = address
        .saturating_sub(held.address())
        .min(held.channels() - 1);
    page.selected.clear();
    page.selected.insert(block.fixture.clone());
    page.anchor = Some(block.fixture.clone());
    page.drag = Some(StripDrag {
        block,
        grabbed_channel,
        target: StripTarget::Over(Some((universe, address))),
    });
    highlight(s, venue_id, tx);
}

pub(crate) fn drag_strip_to(s: &mut Luma, venue_id: &str, target: Option<(u16, u16)>) -> bool {
    let Some(drag) = page_mut(s, venue_id).and_then(|page| page.drag.as_mut()) else {
        return false;
    };
    let StripTarget::Over(over) = &mut drag.target else {
        return false;
    };
    std::mem::replace(over, target) != target
}

/// The grabbed channel lands under the pointer, even when it is in the middle.
pub(crate) fn drop_strip(s: &mut Luma, venue_id: String, target: Option<(u16, u16)>) {
    let Some(page) = page_mut(s, &venue_id) else {
        return;
    };
    let Some(drag) = page
        .drag
        .as_mut()
        .filter(|d| matches!(d.target, StripTarget::Over(_)))
    else {
        return;
    };
    let Some((strip, over)) = target else {
        page.drag = None;
        return;
    };
    drag.target = StripTarget::Pending(strip, over);
    let universe = i64::from(strip);
    let start = i64::from(over) - i64::from(drag.grabbed_channel);
    let block = drag.block.clone();
    if page
        .footprint(&block)
        .is_some_and(|at| at.universe() == strip && i64::from(at.address()) == start)
    {
        page.drag = None;
        return;
    }
    let pending = s
        .library
        .set_fixture_address(&venue_id, &block, universe, start);
    s.spawn(pending, move |s, result, _| match result {
        Ok(()) => reload(s, venue_id),
        Err(error) => {
            let Some(message) = refusal(&error) else {
                if let Some(page) = page_mut(s, &venue_id) {
                    page.drag = None;
                }
                return s.report_failure("The fixture was not moved", error);
            };
            if let Some(page) = page_mut(s, &venue_id) {
                page.drag = None;
                page.strip_refusal = Some((strip, message));
            }
            select_occupant(s, venue_id, universe, start);
        }
    });
}

pub(crate) fn toggle_bind_menu(s: &mut Luma, venue_id: &str, universe: i64) {
    if let Some(page) = page_mut(s, venue_id) {
        page.device_menu = None;
        page.bind_menu = (page.bind_menu != Some(universe)).then_some(universe);
    }
}

pub(crate) fn toggle_device_menu(s: &mut Luma, venue_id: &str, device_id: String, port: i64) {
    if let Some(page) = page_mut(s, venue_id) {
        page.bind_menu = None;
        let key = (device_id, port);
        page.device_menu = (page.device_menu.as_ref() != Some(&key)).then_some(key);
    }
}

pub(crate) fn set_port_universe(
    s: &mut Luma,
    venue_id: String,
    device: &OutputDevice,
    port: &OutputPort,
    target_universe: Option<i64>,
    existing: Vec<DmxRoute>,
) {
    if let Some(page) = page_mut(s, &venue_id) {
        page.device_menu = None;
    }
    let unbinds: Vec<_> = existing
        .iter()
        .map(|route| s.library.unbind_route(route))
        .collect();
    let bind = target_universe.map(|u| s.library.bind_route(u, device, port));
    let work = async move {
        for unbind in unbinds {
            let _ = unbind.await;
        }
        if let Some(bind) = bind {
            let _ = bind.await;
        }
    };
    s.spawn(work, move |s, (), _| reload(s, venue_id));
}

pub(crate) fn bind_universe(
    s: &mut Luma,
    venue_id: String,
    universe: i64,
    device: &OutputDevice,
    port: &OutputPort,
) {
    if let Some(page) = page_mut(s, &venue_id) {
        page.bind_menu = None;
    }
    let pending = s.library.bind_route(universe, device, port);
    s.spawn(pending, move |s, _, _| reload(s, venue_id));
}

pub(crate) fn unbind_universe(s: &mut Luma, venue_id: String, route: &DmxRoute) {
    if let Some(page) = page_mut(s, &venue_id) {
        page.bind_menu = None;
    }
    let pending = s.library.unbind_route(route);
    s.spawn(pending, move |s, _, _| reload(s, venue_id));
}

/// The seam draws that line already: refusals arrive as
/// [`CommandError::Invalid`](luma_lib::error::CommandError::Invalid), whose
/// sentence names the universe, the address and the fixture in the way, and
/// everything else as an internal failure, which is reported in the status
/// bar and logged.
pub(crate) fn refusal(error: &LibraryError) -> Option<String> {
    match error.command() {
        Some(invalid @ luma_lib::error::CommandError::Invalid(_)) => Some(invalid.to_string()),
        _ => None,
    }
}

/// Each divides 512, so every line is full.
pub(crate) const GRID_COLUMNS: [i64; 3] = [128, 64, 32];

pub(crate) const NUMBER_FIELD_WIDTH: f32 = 56.0;
/// The row of chrome over the table, and over the groups beside it, so the
/// two lists start on one line.
pub(crate) const BAND_HEIGHT: f32 = 44.0;

/// One helper rather than an `s` at each call site,
/// because "1 universes" is the kind of thing nobody notices until it ships.
pub(crate) fn plural(count: usize, noun: &str) -> String {
    if count == 1 {
        format!("{count} {noun}")
    } else {
        format!("{count} {noun}s")
    }
}

pub(crate) fn view(s: &Luma, cx: &mut Cx<Luma>, stage: StageElements) -> El {
    let Some(venue) = s.venues.current() else {
        return el().w_full().h_full();
    };
    let Some(page) = rig_ref(s).pages.get(venue) else {
        let venue = venue.to_string();
        return col()
            .w_full()
            .h_full()
            .on_mount(move |s: &mut Luma, _| open(s, venue.clone()))
            .child(luma_ui::float::empty_row("Reading the patch…"));
    };
    let body = match page.view {
        View::Fixtures => row()
            .grow(1.0)
            .min_h(0.0)
            .min_w(0.0)
            .child(crate::table::fixtures_list(page))
            .child(right_pane_view(page, cx)),
        View::Stage => stage(s, cx),
    };
    let page_el = col()
        .key("rig/page")
        .w_full()
        .h_full()
        .clip_rounded(0.0)
        .child(band(page))
        .child(body)
        .agent_node(Role::Card, format!("{} Venue", page.venue_name));
    if let Some((fixture, at)) = &page.menu {
        luma_ui::float::mount(crate::table::row_menu(page, fixture, *at));
    }
    if let Some((fixture, at)) = &page.mode_menu {
        luma_ui::float::mount(crate::table::mode_menu(page, fixture, *at));
    }
    page_el
}

fn right_pane_view(page: &Patch, cx: &mut Cx<Luma>) -> El {
    let mut toggle = luma_ui::float::segmented();
    for pane in [RightPane::Groups, RightPane::Patch] {
        let venue = page.venue_id.clone();
        let active = page.right_pane == pane;
        toggle = toggle.child(
            luma_ui::float::segment(pane.label(), active, &format!("rig/right-{}", pane.label()))
                .on_press(move |s: &mut Luma| show_right_pane(s, &venue, pane))
                .agent_node(Role::Toggle, pane.label())
                .agent_focused(active),
        );
    }

    let mut header = row()
        .h(rpx(34.0))
        .items_center()
        .px(rpx(12.0))
        .gap(rpx(8.0))
        .border_edges([0.0, 0.0, 1.0, 0.0], luma_ui::glass::hairline(0.08))
        .child(toggle);

    match page.right_pane {
        RightPane::Groups => {
            let venue = page.venue_id.clone();
            let dragging = page.dragging_fixtures;
            let hint = if dragging {
                "Drop on a group to add"
            } else if page.has_selection() {
                "Click checkbox to add/remove · click empty space to deselect"
            } else {
                "Click to select · drag fixtures or cells onto a group"
            };
            header = header
                .child(
                    text(hint)
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate()
                        .font(fonts::sans(rpx(11.5), fonts::REGULAR))
                        .color(if dragging {
                            ladder::accent()
                        } else {
                            ladder::foreground_alpha(0.45)
                        }),
                )
                .child(
                    luma_ui::float::btn("New group", "rig/group-create")
                        .h(rpx(24.0))
                        .px(rpx(8.0))
                        .on_press_tx(move |s: &mut Luma, tx| {
                            crate::groups::name_group(s, &venue, None, tx)
                        })
                        .agent_node(Role::Button, "New group")
                        .agent_disabled(page.group_busy),
                );
        }
        RightPane::Patch => {
            let venue = page.venue_id.clone();
            let universes = page.data.as_ref().map_or(0, |d| d.universes.len());
            header = header
                .child(
                    text(plural(universes, "universe"))
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate()
                        .font(fonts::sans(rpx(11.5), fonts::REGULAR))
                        .color(ladder::foreground_alpha(0.45)),
                )
                .child(zoom_button(page, false))
                .child(zoom_button(page, true))
                .child(
                    luma_ui::float::btn("Auto patch", "rig/patch-auto")
                        .h(rpx(24.0))
                        .px(rpx(8.0))
                        .on_press(move |s: &mut Luma| auto_patch(s, venue.clone()))
                        .agent_node(Role::Button, "Auto patch"),
                );
        }
    }

    let content = match page.right_pane {
        RightPane::Groups => crate::groups::pool_body(page, cx),
        RightPane::Patch => col()
            .grow(1.0)
            .min_h(0.0)
            .min_w(0.0)
            .child(
                el().grow(1.0)
                    .min_h(0.0)
                    .w_full()
                    .child(crate::footprint::universes(page, cx)),
            )
            .child(
                el().h_frac(0.45)
                    .min_h(rpx(140.0))
                    .w_full()
                    .border_edges([1.0, 0.0, 0.0, 0.0], ladder::trim())
                    .child(crate::table::patch_table(page)),
            ),
    };

    col()
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .clip_rounded(0.0)
        .border_edges([0.0, 0.0, 0.0, 1.0], luma_ui::glass::hairline(0.10))
        .child(header)
        .child(content)
}

fn band(page: &Patch) -> El {
    let mut segments = luma_ui::float::segmented();
    for view in page.views() {
        let venue = page.venue_id.clone();
        let shown = page.view == view;
        segments = segments.child(
            luma_ui::float::segment(view.label(), shown, &format!("rig/view-{}", view.label()))
                .on_press(move |s: &mut Luma| show_view(s, venue.clone(), view))
                .agent_node(Role::Toggle, view.label())
                .agent_focused(shown),
        );
    }
    let said = subtitle(page);
    let mut band = row()
        .h(rpx(BAND_HEIGHT))
        .px(rpx(12.0))
        .items_center()
        .gap(rpx(8.0))
        .border_edges([0.0, 0.0, 1.0, 0.0], luma_ui::glass::hairline(0.08))
        .child(segments)
        .child(
            text(said.clone())
                .grow(1.0)
                .min_w(0.0)
                .truncate()
                .font(fonts::sans(rpx(11.5), fonts::REGULAR))
                .color(ladder::foreground_alpha(0.55))
                .agent_node(Role::Text, said),
        );
    if page.view == View::Stage {
        band = band.child(
            luma_ui::float::btn("Add", "rig/stage-add")
                .child(luma_ui::float::key_hint_text("A", ""))
                .on_press_tx(|s: &mut Luma, tx| s.emit(Event::OpenStageChooser, tx))
                .agent_node(Role::Button, "Add element"),
        );
    }
    band
}

fn zoom_button(page: &Patch, closer: bool) -> El {
    let (icon, label, key) = if closer {
        (
            luma_ui::icons::IconName::Plus,
            "Larger cells",
            "rig/patch-zoom-in",
        )
    } else {
        (
            luma_ui::icons::IconName::Minus,
            "Smaller cells",
            "rig/patch-zoom-out",
        )
    };
    let at_end = if closer {
        page.grid_zoom + 1 >= GRID_COLUMNS.len()
    } else {
        page.grid_zoom == 0
    };
    let venue = page.venue_id.clone();
    let mut button = luma_ui::float::icon_btn(icon, key)
        .on_press(move |s: &mut Luma| zoom_grid(s, &venue, closer));
    if at_end {
        button = button.opacity(0.35);
    }
    button
        .agent_node(Role::Button, label)
        .agent_disabled(at_end)
}

fn subtitle(page: &Patch) -> String {
    if let Some(notice) = &page.notice {
        return notice.message.clone();
    }
    if page.load_failed {
        return "Could not read the patch".into();
    }
    let Some(data) = page.data.as_ref() else {
        return "Reading the patch…".into();
    };
    let mut line = format!(
        "{} · {}",
        plural(data.fixtures.len(), "fixture"),
        plural(data.groups.len(), "group"),
    );
    if page.has_selection() {
        if page.selected.is_empty() {
            line.push_str(&format!(
                " · {} selected",
                plural(page.selected_heads.len(), "cell")
            ));
        } else {
            line.push_str(&format!(" · {} selected", page.selection_count()));
        }
    }
    line
}
