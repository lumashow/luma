use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use luma_core::Luma;
use luma_lib::models::groups::FixtureGroup;
use luma_lib::services::groups::GroupNames;
use luma_patterns as p;
use luma_patterns::clip_graph::{ClipGraph, Input, Kind};
use luma_patterns::{BlendMode, ClipPreset, Selection};
use luma_ui::text_input::TextInput;
use rune::Tx;

mod add;
mod browser;
mod canvas;
pub mod edit;
mod effects;
mod graph;
pub use effects::{Property, inspector};
mod graph_view;
pub mod picker;
mod place;
mod view;

pub use browser::{PresetDrag, THUMB_BEATS};
pub use luma_arrange_doc::blend_modes;
pub use view::{back, panel};

const ARG_FLUSH: Duration = Duration::from_millis(250);

/// One per open body; the host finds that body whether it is shown or
/// parked, so an answer lands where it was asked.
pub trait Host: Send + Sync + 'static {
    fn sheet<'a>(&self, s: &'a Luma) -> Option<&'a State>;
    fn sheet_mut<'a>(&self, s: &'a mut Luma) -> Option<&'a mut State>;
    fn venue(&self, s: &Luma) -> Option<String>;
    /// `None` while the sheet browses presets.
    fn subject<'a>(&self, s: &'a Luma) -> Option<Subject<'a>>;
    fn count(&self, s: &Luma) -> usize;
    /// `None` when the bodies' shapes differ.
    fn shape(&self, s: &Luma) -> Option<String>;
    /// A Perform pattern has no timeline to have one on.
    fn beats(&self, s: &Luma) -> Option<Beats>;
    /// Only timeline clips have a span and fade handles.
    fn properties(&self, _s: &Luma) -> Vec<(Property, f64, &'static str)> {
        Vec::new()
    }
    fn set_property(&self, _s: &mut Luma, _property: Property, _value: f64, _tx: &mut Tx) {}
    /// Apply `edit` to every body of the subject now, each checked with
    /// [`edited`]; `first` opens a burst (a track editor records its History
    /// checkpoint). A body the edit leaves failing its checks keeps its old
    /// one.
    fn live(
        &self,
        s: &mut Luma,
        first: bool,
        edit: &mut dyn FnMut(&mut p::Clip),
        tx: &mut Tx,
    ) -> Live;
    fn flush(&self, s: &mut Luma, tx: &mut Tx);
    fn blend(&self, s: &mut Luma, mode: BlendMode, tx: &mut Tx);
    /// A pattern needs a name: a cleared field names it after its summary
    /// ([`live_rename`]). False when that changed nothing.
    fn rename(&self, s: &mut Luma, name: String, tx: &mut Tx) -> bool;
    fn place_preset(&self, s: &mut Luma, preset: &'static ClipPreset, tx: &mut Tx);
    fn hover_preset(&self, _s: &mut Luma, _preset: &'static ClipPreset, _over: bool, _tx: &mut Tx) {
    }
    fn drags_presets(&self) -> bool {
        false
    }
    fn preset_drag(&self, row: rune::El, _preset: &'static ClipPreset) -> rune::El {
        row
    }
    /// A preset's strip on the host's own rig, `size` points, once the host
    /// has rendered one.
    fn thumbnail(
        &self,
        _s: &Luma,
        _preset: &'static ClipPreset,
        _size: [f32; 2],
    ) -> Option<rune::El> {
        None
    }
}

pub type HostRef = Arc<dyn Host>;

pub struct Subject<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub summary: Option<&'a str>,
    pub selection: &'a Selection,
    pub seed: u64,
    pub graph: &'a ClipGraph,
    pub blend: BlendMode,
}

impl Subject<'_> {
    /// What the name field reads while it is empty, and what a cleared name
    /// becomes: the graph's summary.
    pub fn placeholder(&self) -> String {
        self.summary
            .map_or_else(|| self.graph.summary(), str::to_owned)
    }
}

/// The playhead is in beats since the subject's start.
#[derive(Clone, Copy, Debug)]
pub struct Beats {
    pub start: f64,
    pub length: f64,
    pub elapsed: f64,
    pub playing: bool,
}

#[derive(Default)]
pub struct Live {
    pub changed: bool,
    pub refused: Option<String>,
}

/// Owned by its host, one per body.
pub struct State {
    folded: std::collections::BTreeSet<String>,
    groups: Groups,
    built: Option<Built>,
    browser: browser::State,
    open: Option<Menu>,
    burst: bool,
    flush_gen: u64,
    /// The value an input held before it was wired, by node and input, so
    /// taking the wire out gives it back.
    last: HashMap<(String, String), Input>,
    error: Option<String>,
    canvas: canvas::State,
    heads: Heads,
    spares: graph::Spares,
}

impl Default for State {
    fn default() -> Self {
        Self {
            folded: Default::default(),
            groups: Groups::NotAsked,
            built: None,
            browser: browser::State::default(),
            open: None,
            burst: false,
            flush_gen: 0,
            last: HashMap::new(),
            error: None,
            canvas: canvas::State::default(),
            heads: Heads::default(),
            spares: graph::Spares::default(),
        }
    }
}

impl State {
    pub fn set_error(&mut self, message: Option<String>) {
        self.error = message;
    }

    pub fn invalidate(&mut self) {
        self.built = None;
    }

    pub fn owes_write(&self) -> bool {
        self.burst
    }

    pub fn dismiss_menu(&mut self) -> bool {
        self.open.take().is_some()
            | self.canvas.adding.take().is_some()
            | self.canvas.card_menu.take().is_some()
            | self.canvas.port_menu.take().is_some()
            | self.canvas.cancel()
    }

    pub fn hovered_preset(&self) -> Option<&str> {
        self.browser.hovered.as_deref()
    }
    /// The preset on the stand-in rig, once those have rendered.
    pub fn browser_strip(&self, preset: &ClipPreset) -> Option<luma_arrange_doc::Preview> {
        browser::stand_in(&self.browser, preset)
    }
}

/// `cells` is `None` until the answer lands.
#[derive(Default)]
struct Heads {
    key: Option<(String, String, Option<usize>)>,
    cells: Option<Rc<[p::Cell]>>,
}

enum Groups {
    NotAsked,
    Loading,
    Ready(Rc<Vec<FixtureGroup>>),
}

impl Groups {
    /// What the selection control reads: All, or the names of the groups it
    /// unions. A deleted group is still listed, and selects nothing. A group
    /// is unnamed until the groups are read.
    fn shown(&self, selection: &Selection) -> String {
        let Selection::Groups(ids) = selection else {
            return "All".into();
        };
        let Self::Ready(rows) = self else {
            return String::new();
        };
        if ids.is_empty() {
            return "Nothing".into();
        }
        let names = GroupNames::of_rows(rows);
        ids.iter()
            .map(|id| names.name(id).unwrap_or("Deleted group"))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// The color editor's two menus are its own.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Menu {
    Effect,
    Blend,
    Source(usize),
}

struct Built {
    properties: Vec<(Property, luma_ui::arg::number::DraftedNumber, &'static str)>,
    primary: String,
    count: usize,
    /// `None` when the bodies' shapes differ, which leaves only the name to
    /// edit.
    shape: Option<String>,
    layout: Option<String>,
    name: TextInput,
    synced_name: (String, String),
    blend: BlendMode,
    output: Option<Kind>,
    graph: Option<ClipGraph>,
    controls: Option<graph::Controls>,
}

pub(crate) fn sheet_of<'a>(host: &HostRef, s: &'a mut Luma) -> &'a mut State {
    host.sheet_mut(s)
        .expect("a sheet's controls live only while its host holds it")
}

pub(crate) fn name_of<'a>(host: &HostRef, s: &'a mut Luma) -> &'a mut TextInput {
    let sheet = sheet_of(host, s);
    match sheet.built.as_mut() {
        Some(built) => &mut built.name,
        None => &mut sheet.spares.name,
    }
}

pub(crate) fn with_sheet(host: &HostRef, s: &mut Luma, edit: impl FnOnce(&mut State)) {
    if let Some(sheet) = host.sheet_mut(s) {
        edit(sheet);
    }
}

pub(crate) fn shown_graph(host: &HostRef, s: &Luma) -> Option<ClipGraph> {
    Some(host.subject(s)?.graph.clone())
}

/// A host may call [`sync`] itself after an edit to skip that frame.
pub(crate) fn stale(host: &HostRef, s: &Luma) -> bool {
    let Some(sheet) = host.sheet(s) else {
        return false;
    };
    if matches!(sheet.groups, Groups::NotAsked) {
        return true;
    }
    let Some(subject) = host.subject(s) else {
        return sheet.built.is_some() || browser::stale(&sheet.browser);
    };
    let Some(built) = &sheet.built else {
        return true;
    };
    if built.primary != subject.id || built.count != host.count(s) {
        return true;
    }
    if heads_wanted(host, s).is_some_and(|key| sheet.heads.key.as_ref() != Some(&key)) {
        return true;
    }
    !built
        .properties
        .iter()
        .map(|(p, field, unit)| (*p, field.value(), *unit))
        .eq(host.properties(s))
        || built.blend != subject.blend
        || (built.synced_name != (subject.name.to_owned(), subject.placeholder())
            && !built.name.is_focused())
        || match &built.shape {
            Some(_) => built.graph.as_ref() != Some(subject.graph) || host.shape(s) != built.shape,
            None => host.shape(s).is_some(),
        }
}

pub fn sync(host: &HostRef, s: &mut Luma, tx: &mut Tx) {
    ensure_groups(host, s);
    ensure_heads(host, s);
    let Some(primary) = host.subject(s).map(|subject| subject.id.to_owned()) else {
        if let Some(sheet) = host.sheet_mut(s) {
            sheet.open = None;
            sheet.built = None;
        }
        browser::sync(host, s, tx);
        return;
    };
    with_sheet(host, s, |sheet| browser::leave(&mut sheet.browser));
    let shape = host.shape(s);
    let count = host.count(s);
    let rebuild = match host.sheet(s).and_then(|sheet| sheet.built.as_ref()) {
        Some(built) => built.primary != primary || built.count != count,
        None => true,
    };
    if rebuild {
        let Some(built) = build(host, s, primary) else {
            return;
        };
        with_sheet(host, s, |sheet| {
            sheet.open = None;
            sheet.folded.clear();
            sheet.last.clear();
            sheet.error = None;
            sheet.canvas = canvas::State::default();
            sheet.built = Some(built);
        });
    }
    let graph = shape
        .as_ref()
        .and_then(|_| Some(host.subject(s)?.graph.clone()));
    let layout = graph.as_ref().map(edit::layout);
    let reshaped = host
        .sheet(s)
        .and_then(|sheet| sheet.built.as_ref())
        .is_some_and(|built| built.shape != shape || built.layout != layout);
    if reshaped {
        let controls = graph.as_ref().map(graph::build);
        with_sheet(host, s, |sheet| {
            if let Some(built) = sheet.built.as_mut() {
                built.shape = shape;
                built.layout = layout;
                built.graph = graph;
                built.controls = controls;
            }
        });
    }
    resync(host, s);
}

fn ensure_groups(host: &HostRef, s: &mut Luma) {
    let Some(sheet) = host.sheet(s) else {
        return;
    };
    if !matches!(sheet.groups, Groups::NotAsked) {
        return;
    }
    let Some(venue) = host.venue(s) else {
        return;
    };
    with_sheet(host, s, |sheet| sheet.groups = Groups::Loading);
    let pending = s.library.venue_groups(&venue);
    let host = host.clone();
    s.spawn(pending, move |s, rows, _| {
        with_sheet(&host, s, |sheet| {
            sheet.groups = Groups::Ready(Rc::new(rows.unwrap_or_default()));
        });
    });
}

fn heads_wanted(host: &HostRef, s: &Luma) -> Option<(String, String, Option<usize>)> {
    let subject = host.subject(s)?;
    let graph = subject.graph;
    if !graph.nodes.values().any(|node| node.kind == Kind::Space) {
        return None;
    }
    Some((
        host.venue(s)?,
        subject.selection.to_value().to_string(),
        graph.laser().map(|laser| laser.count),
    ))
}

fn ensure_heads(host: &HostRef, s: &mut Luma) {
    let Some(key) = heads_wanted(host, s) else {
        return;
    };
    let Some(sheet) = host.sheet_mut(s) else {
        return;
    };
    if sheet.heads.key.as_ref() == Some(&key) {
        return;
    }
    sheet.heads = Heads {
        key: Some(key.clone()),
        cells: None,
    };
    let selection = host
        .subject(s)
        .map_or_else(Selection::all, |subject| subject.selection.clone());
    let pending = s.library.selection_cells(&key.0, &selection, key.2);
    let host = host.clone();
    s.spawn(pending, move |s, cells, _| {
        with_sheet(&host, s, |sheet| {
            if sheet.heads.key.as_ref() != Some(&key) {
                return;
            }
            sheet.heads.cells = Some(cells.unwrap_or_default().into());
        });
    });
}

fn build(host: &HostRef, s: &Luma, primary: String) -> Option<Built> {
    host.sheet(s)?;
    let subject = host.subject(s);
    let name_text = subject
        .as_ref()
        .map_or_else(String::new, |subject| subject.name.to_owned());
    let placeholder = subject
        .as_ref()
        .map_or_else(String::new, Subject::placeholder);
    let mut name = TextInput::search(placeholder.clone());
    name.set_text(name_text.clone());
    Some(Built {
        properties: Vec::new(),
        primary,
        count: host.count(s),
        shape: None,
        layout: None,
        name,
        synced_name: (name_text, placeholder),
        blend: subject
            .as_ref()
            .map_or(BlendMode::Replace, |subject| subject.blend),
        output: subject.and_then(|subject| subject.graph.output_kind()),
        graph: None,
        controls: None,
    })
}

/// Anything that rewrites the subject — an undo, a lost write reloading,
/// another gesture — includes this sheet's own edits, whose echo the synced
/// copies filter out: a value the sheet itself wrote comes back equal, so a
/// widget's in-progress state survives.
fn resync(host: &HostRef, s: &mut Luma) {
    let Some(subject) = host.subject(s) else {
        return;
    };
    let name = (subject.name.to_owned(), subject.placeholder());
    let properties = host.properties(s);
    let blend = subject.blend;
    let graph = subject.graph.clone();
    let Some(sheet) = host.sheet_mut(s) else {
        return;
    };
    let Some(built) = sheet.built.as_mut() else {
        return;
    };
    built.properties.truncate(properties.len());
    for (i, (p, value, unit)) in properties.into_iter().enumerate() {
        if let Some((key, field, suffix)) = built.properties.get_mut(i)
            && *key == p
            && *suffix == unit
        {
            if field.value() != value {
                field.set_value(value);
            }
        } else {
            built.properties.truncate(i);
            let max = if p == Property::Opacity {
                100.
            } else {
                f64::MAX
            };
            let field = luma_ui::arg::number::DraftedNumber::new(p.label(), value, 0., max, 100.)
                .with_text_size(12.)
                .with_unit(unit);
            built.properties.push((p, field, unit));
        }
    }
    built.blend = blend;
    built.output = graph.output_kind();
    if built.synced_name != name && !built.name.is_focused() {
        built.name.set_placeholder(name.1.clone());
        built.name.set_text(name.0.clone());
        built.synced_name = name;
    }
    if built.shape.is_some() {
        if let Some(controls) = built.controls.as_mut() {
            graph::sync(controls, &graph);
        }
        built.graph = Some(graph);
    }
}

pub fn edited(
    library: &p::Library,
    id: &str,
    body: &p::Clip,
    edit: &mut dyn FnMut(&mut p::Clip),
) -> Result<Option<p::Clip>, String> {
    let mut edited = body.clone();
    edit(&mut edited);
    edited.graph.prune_controls();
    if edited == *body {
        return Ok(None);
    }
    p::Score::validate_clip(library, id, &edited).map_err(|error| error.to_string())?;
    Ok(Some(edited))
}

/// The first edit of a burst opens it; the flush closes it, so a whole
/// picker drag is one undo step and one write.
pub fn sheet_live(host: &HostRef, s: &mut Luma, tx: &mut Tx, mut edit: impl FnMut(&mut p::Clip)) {
    let Some(first) = host.sheet(s).map(|sheet| !sheet.burst) else {
        return;
    };
    let Live { changed, refused } = host.live(s, first, &mut edit, tx);
    with_sheet(host, s, |sheet| {
        sheet.error = refused;
        if changed {
            sheet.burst = true;
        }
    });
    if changed {
        schedule_flush(host, s);
    }
    sync(host, s, tx);
}

pub fn graph_live(host: &HostRef, s: &mut Luma, tx: &mut Tx, mut edit: impl FnMut(&mut ClipGraph)) {
    sheet_live(host, s, tx, |clip| edit(&mut clip.graph));
}

pub fn selection_live(
    host: &HostRef,
    s: &mut Luma,
    tx: &mut Tx,
    mut edit: impl FnMut(&mut Selection),
) {
    sheet_live(host, s, tx, |clip| edit(&mut clip.selection));
}

pub fn live_blend(host: &HostRef, s: &mut Luma, mode: BlendMode, tx: &mut Tx) {
    sheet_live(host, s, tx, |clip| {
        let output = clip.graph.output_kind().map_or("color", Kind::name);
        if blend_modes(output).contains(&mode) {
            clip.blend_mode = mode;
        }
    });
}

pub fn live_rename(host: &HostRef, s: &mut Luma, name: String, tx: &mut Tx) -> bool {
    let named = |summary: &str| {
        if name.is_empty() {
            summary.to_owned()
        } else {
            name.clone()
        }
    };
    let unchanged = host
        .subject(s)
        .is_none_or(|subject| subject.name == named(&subject.placeholder()));
    if unchanged {
        return false;
    }
    sheet_live(host, s, tx, |clip| clip.name = named(&clip.graph.summary()));
    true
}

fn schedule_flush(host: &HostRef, s: &mut Luma) {
    let Some(sheet) = host.sheet_mut(s) else {
        return;
    };
    sheet.flush_gen += 1;
    let generation = sheet.flush_gen;
    let host = host.clone();
    s.after(ARG_FLUSH, move |s, tx| {
        let due = host.sheet_mut(s).is_some_and(|sheet| {
            let due = sheet.flush_gen == generation;
            if due {
                sheet.burst = false;
            }
            due
        });
        if due {
            host.flush(s, tx);
        }
    });
}

pub fn flush_now(host: &HostRef, s: &mut Luma, tx: &mut Tx) {
    let owed = host.sheet_mut(s).is_some_and(|sheet| {
        let owed = sheet.burst;
        sheet.burst = false;
        sheet.flush_gen += 1;
        owed
    });
    if owed {
        host.flush(s, tx);
    }
}

fn rename_subject(host: &HostRef, s: &mut Luma, tx: &mut Tx) {
    let Some(name) = host
        .sheet(s)
        .and_then(|sheet| sheet.built.as_ref())
        .map(|built| built.name.text().trim().to_owned())
    else {
        return;
    };
    if !host.rename(s, name, tx) {
        with_sheet(host, s, |sheet| {
            if let Some(built) = sheet.built.as_mut() {
                built.synced_name = Default::default();
            }
        });
    }
    sync(host, s, tx);
}

/// The picker's answer, [`luma_core::Event::FixturesPicked`], comes back to
/// the host that owns the active body, which hands it to [`fixtures_picked`].
///
/// The sheet reads out what the dialog cannot see for itself: what the
/// selection currently is, and the venue's groups the sheet already loaded to
/// name it — asking for them twice would be a second load of the same list.
fn pick_fixtures(host: &HostRef, s: &mut Luma, tx: &mut Tx) {
    let (Some(sheet), Some(venue)) = (host.sheet(s), host.venue(s)) else {
        return;
    };
    let groups = match &sheet.groups {
        Groups::Ready(rows) => rows
            .iter()
            .filter_map(|group| Some((group.id.clone(), group.name.clone()?)))
            .collect(),
        Groups::NotAsked | Groups::Loading => Vec::new(),
    };
    let selection = host
        .subject(s)
        .map_or_else(Selection::all, |subject| subject.selection.clone());
    s.emit(
        luma_core::Event::OpenFixturePicker {
            venue,
            groups,
            selection,
        },
        tx,
    );
}

pub fn fixtures_picked(host: &HostRef, s: &mut Luma, chosen: &Selection, tx: &mut Tx) {
    selection_live(host, s, tx, |selection| *selection = chosen.clone());
}

pub(crate) fn sentence_case(label: &str) -> String {
    let mut chars = label.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}
