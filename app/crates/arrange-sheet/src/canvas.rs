//! Each card sits where its node is placed ([`crate::place`]): where the
//! editor stored it, or where the graph puts a node nobody has moved. A card
//! dragged by its body moves, with every selected card; on release the
//! editor stores every card's place, in one edit.
//!
//! The cards and their wires are laid out once, at actual size and in canvas
//! points, on one layer, which the camera moves and scales as it is drawn
//! ([`Camera`], [`Lens`]). A pan or a zoom builds and lays out nothing: the
//! wires move with their ports in the same frame, and a card zooms whole,
//! whatever it holds. Once the camera rests, the view is built again, for
//! what says the zoom in words.
//!
//! Pointer conventions, as node editors have them: a mouse wheel zooms about
//! the pointer, as does a pinch or a scroll with Ctrl or Cmd; a trackpad
//! scroll pans, and so does a middle-button drag or an Alt drag. A drag on
//! the bare canvas draws a box that selects the cards it meets; Shift adds
//! to the selection.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use luma_core::Luma;
use luma_patterns::clip_graph::{ClipGraph, Input, Kind, definition};
use luma_ui::ladder::Signal;
use rune::{Live, LiveRev, LiveText, Tx};

use crate::add::Adding;
use crate::edit::{self, Ty};
use crate::graph::{Pick, input_label, links, restore};
use crate::place::{self, Card};
use crate::{HostRef, shown_graph, with_sheet};

pub(crate) const NODE_W: f32 = 264.;
pub(crate) const NODE_W_WIDE: f32 = 440.;
pub(crate) const NODE_PAD: f32 = 12.;
pub(crate) const NODE_FIELD_W: f32 = NODE_W - 2. * NODE_PAD;
pub(crate) const COLUMN_GAP: f32 = 72.;
pub(crate) const NODE_GAP: f32 = 20.;
pub(crate) const TOOLBAR_INSET: f32 = 10.;
/// The room the camera leaves round the graph it frames, in screen points.
const CANVAS_PAD: f32 = 24.;
const CANVAS_TOP: f32 = 24.;
pub(crate) const PORT: f32 = 12.;
/// In screen points.
const SNAP: f32 = 28.;
const WIRE_HOVER: f32 = 6.;
/// How far a wire's curve reaches out of a port before it turns, at least
/// and as a share of the run between the ports.
const WIRE_REACH: f32 = 48.;
const WIRE_BEND: f32 = 0.5;
const WIRE_STEPS: usize = 24;
pub(crate) const WIRE_WIDTH: f32 = 2.;
const MIN_ZOOM: f32 = 0.35;
const MAX_ZOOM: f32 = 1.75;
const ZOOM_STEP: f32 = 1.2;
/// Zoom per pixel of wheel travel, and per line of a mouse wheel.
pub(crate) const ZOOM_PER_PIXEL: f32 = 0.004;
pub(crate) const PIXELS_PER_LINE: f32 = 20.;
/// A press that travels less than this is a click, in screen points.
const CLICK: f32 = 3.;
/// How long the camera holds still before the view is built again.
const SETTLE: Duration = Duration::from_millis(150);
/// A port that moves on its card by less than this, in canvas points, has
/// not moved.
const PORT_DRIFT: f32 = 0.25;

/// A point in window points, or in canvas points on the canvas.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Pt {
    pub x: f32,
    pub y: f32,
}

impl Pt {
    pub(crate) const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }

    pub(crate) fn plus(self, other: Pt) -> Pt {
        Pt::new(self.x + other.x, self.y + other.y)
    }

    pub(crate) fn minus(self, other: Pt) -> Pt {
        Pt::new(self.x - other.x, self.y - other.y)
    }

    pub(crate) fn times(self, k: f32) -> Pt {
        Pt::new(self.x * k, self.y * k)
    }

    fn rounded(self) -> Pt {
        Pt::new(self.x.round(), self.y.round())
    }
}

/// Where the canvas origin is drawn, from the canvas's top left in screen
/// points, and at what size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Camera {
    pub offset: Pt,
    pub zoom: f32,
}

/// The camera as drawn, which the canvas layer and the grid read as they
/// paint: setting it builds nothing.
#[derive(Clone)]
pub(crate) struct Lens {
    pub offset: Live<[f32; 2]>,
    pub zoom: Live<f32>,
    /// The grid paints again when this moves.
    pub grid: LiveRev,
    /// The zoom in words, on its button.
    pub percent: LiveText,
    /// How far a move has carried its cards, in canvas points.
    pub carried: Live<[f32; 2]>,
    /// The wires paint again when this moves.
    pub wires: LiveRev,
}

impl Default for Lens {
    fn default() -> Self {
        Self {
            offset: Live::new([0., 0.]),
            zoom: Live::new(1.),
            grid: LiveRev::new(),
            percent: LiveText::new(percent(1.)),
            carried: Live::new([0., 0.]),
            wires: LiveRev::new(),
        }
    }
}

impl Lens {
    pub(crate) fn camera(&self) -> Camera {
        let [x, y] = self.offset.get();
        Camera {
            offset: Pt::new(x, y),
            zoom: self.zoom.get(),
        }
    }

    /// Draws `camera` from the next frame.
    pub(crate) fn show(&self, camera: Camera) {
        let panned = self.offset.set([camera.offset.x, camera.offset.y]);
        let zoomed = self.zoom.set(camera.zoom);
        if panned || zoomed {
            self.grid.bump();
        }
        if zoomed {
            self.percent.set(percent(camera.zoom));
        }
    }

    /// Draws the cards a move carries `by` from their places, and their
    /// wires with them, from the next frame.
    pub(crate) fn carry(&self, by: Pt) {
        if self.carried.set([by.x, by.y]) {
            self.wires.bump();
        }
    }
}

pub(crate) fn percent(zoom: f32) -> String {
    format!("{:.0}%", zoom * 100.)
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Source {
    Node(String),
    Draft(usize),
}

/// The graph may hold only nodes the output reaches, so it waits here
/// until its output is wired.
#[derive(Clone, Debug)]
pub(crate) struct Draft {
    pub kind: Kind,
    /// Given to the node when it joins the graph.
    pub settings: &'static [(&'static str, &'static str)],
    /// Its top left on the canvas.
    pub at: Pt,
}

#[derive(Clone, Debug)]
pub(crate) enum Gesture {
    /// Window points.
    Pan { last: Pt },
    /// `at` in window points.
    Wire {
        from: Source,
        detach: Option<Port>,
        at: Pt,
        snap: Option<Port>,
    },
    /// `from` in window points; the cards' places as the press found them,
    /// and how far they have come, in canvas points. The cards are drawn
    /// carried until the release places them.
    Move {
        from: Pt,
        start: BTreeMap<String, Pt>,
        by: Pt,
        moved: bool,
    },
    MoveDraft {
        index: usize,
        from: Pt,
        start: Pt,
        by: Pt,
    },
    /// Window points. `kept` is what was selected before, which Shift adds to.
    Marquee {
        from: Pt,
        to: Pt,
        kept: BTreeSet<String>,
    },
}

pub(crate) type Port = (String, String);

/// As last laid out. Laying out ignores the camera, so a pan or a zoom
/// changes none of it.
#[derive(Default, Clone, Debug)]
pub(crate) struct Geometry {
    /// `[x, y, w, h]` of the canvas, in window points.
    pub canvas: [f32; 4],
    /// Each port's centre from its card's top left, in canvas points, so a
    /// wire follows a card as it moves.
    pub outputs: BTreeMap<String, Pt>,
    pub drafts: BTreeMap<usize, Pt>,
    pub inputs: BTreeMap<Port, Pt>,
    /// Each card's size, in canvas points.
    pub sizes: BTreeMap<String, [f32; 2]>,
}

/// Whether a port's place on its card, `at`, is news.
pub(crate) fn port_moved(was: Option<Pt>, at: Pt) -> bool {
    was.is_none_or(|was| distance(was, at) > PORT_DRIFT)
}

/// Where each port is on the canvas, from where its card is now.
#[derive(Default)]
pub(crate) struct Ends {
    outputs: BTreeMap<String, Pt>,
    drafts: BTreeMap<usize, Pt>,
    inputs: BTreeMap<Port, Pt>,
}

impl Ends {
    pub(crate) fn of(state: &State, cards: &BTreeMap<String, Card>) -> Self {
        let geometry = &state.geometry;
        let at = |id: &str| cards.get(id).map(|card| card.at);
        Self {
            outputs: geometry
                .outputs
                .iter()
                .filter_map(|(id, on)| Some((id.clone(), at(id)?.plus(*on))))
                .collect(),
            drafts: geometry
                .drafts
                .iter()
                .filter_map(|(index, on)| Some((*index, state.drafts.get(*index)?.at.plus(*on))))
                .collect(),
            inputs: geometry
                .inputs
                .iter()
                .filter_map(|(port, on)| Some((port.clone(), at(&port.0)?.plus(*on))))
                .collect(),
        }
    }

    pub(crate) fn output(&self, from: &Source) -> Option<Pt> {
        match from {
            Source::Node(id) => self.outputs.get(id).copied(),
            Source::Draft(index) => self.drafts.get(index).copied(),
        }
    }

    pub(crate) fn input(&self, to: &Port) -> Option<Pt> {
        self.inputs.get(to).copied()
    }
}

/// Reset when the subject changes.
pub(crate) struct State {
    /// `None` until the view moves: at rest the camera frames the graph
    /// ([`rest`]).
    pub camera: Option<Camera>,
    pub lens: Lens,
    /// Counts camera moves, so only the last one's settling builds the view.
    settle: u64,
    pub selected: BTreeSet<String>,
    pub gesture: Option<Gesture>,
    pub hover: Option<Port>,
    /// Never set together with `selected`.
    pub wire: Option<Port>,
    pub drafts: Vec<Draft>,
    pub wide: BTreeSet<String>,
    /// Curve cards opened (true) or closed (false) by hand
    /// ([`curve_open`]).
    pub expanded: BTreeMap<String, bool>,
    pub defaults: BTreeSet<String>,
    pub adding: Option<Adding>,
    pub card_menu: Option<(String, Pt)>,
    /// An input's sources, from a right click on its row.
    pub port_menu: Option<(Port, Pt)>,
    pub rename: Option<Rename>,
    /// Outside `rename` because the field still reads it in the event that
    /// ends the rename.
    pub rename_field: luma_ui::text_input::TextInput,
    pub rename_error: Option<(String, String)>,
    pub geometry: Geometry,
    /// Where the pointer last was over the canvas, in window points, which
    /// is where a typed Shift+A opens the add menu.
    pub pointer: Option<Pt>,
    /// Every card's place while a move runs, so the cards not moving hold
    /// still.
    pub held: Option<BTreeMap<String, Pt>>,
}

pub(crate) struct Rename {
    pub id: String,
    /// `None` while the node's own name is being typed.
    pub setting: Option<String>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            camera: None,
            lens: Lens::default(),
            settle: 0,
            selected: BTreeSet::new(),
            gesture: None,
            hover: None,
            wire: None,
            drafts: Vec::new(),
            wide: BTreeSet::new(),
            expanded: BTreeMap::new(),
            defaults: BTreeSet::new(),
            adding: None,
            card_menu: None,
            port_menu: None,
            rename: None,
            rename_field: luma_ui::text_input::TextInput::search(""),
            rename_error: None,
            geometry: Geometry::default(),
            pointer: None,
            held: None,
        }
    }
}

impl State {
    pub(crate) fn dragging(&self) -> Option<(&Source, Option<&Port>)> {
        match &self.gesture {
            Some(Gesture::Wire { from, detach, .. }) => Some((from, detach.as_ref())),
            _ => None,
        }
    }

    /// Whether a move carries the card whose output is `card`.
    pub(crate) fn carries(&self, card: &Source) -> bool {
        match (&self.gesture, card) {
            (Some(Gesture::Move { start, .. }), Source::Node(id)) => start.contains_key(id),
            (Some(Gesture::MoveDraft { index, .. }), Source::Draft(at)) => index == at,
            _ => false,
        }
    }

    /// A move put back where it started counts.
    pub(crate) fn cancel(&mut self) -> bool {
        let gesture = self.gesture.take();
        if matches!(
            gesture,
            Some(Gesture::Move { .. } | Gesture::MoveDraft { .. })
        ) {
            self.lens.carry(Pt::default());
            self.held = None;
        }
        matches!(
            gesture,
            Some(Gesture::Wire { .. } | Gesture::Move { .. } | Gesture::MoveDraft { .. })
        )
    }

    /// The camera as drawn.
    pub(crate) fn drawn(&self) -> Camera {
        self.lens.camera()
    }

    fn origin(&self) -> Pt {
        let [x, y, _, _] = self.geometry.canvas;
        Pt::new(x, y)
    }

    /// From where a point is laid out in the window to the canvas: laying
    /// out ignores the camera.
    pub(crate) fn laid_out(&self, at: Pt) -> Pt {
        at.minus(self.origin())
    }

    /// From a point in the window, as drawn, to the canvas.
    pub(crate) fn world(&self, at: Pt) -> Pt {
        let camera = self.drawn();
        at.minus(self.origin())
            .minus(camera.offset)
            .times(1. / camera.zoom)
    }

    /// From a point on the canvas to where it is drawn in the window.
    pub(crate) fn screen(&self, at: Pt) -> Pt {
        let camera = self.drawn();
        self.origin()
            .plus(camera.offset)
            .plus(at.times(camera.zoom))
    }

    /// The camera stays where it is drawn from now on, rather than framing
    /// the graph as it changes.
    fn hold(&mut self) {
        if self.camera.is_none() {
            self.camera = Some(self.drawn());
        }
    }

    fn move_to(&mut self, camera: Camera) {
        self.camera = Some(camera);
        self.lens.show(camera);
    }

    fn zoom_about(&mut self, about: Pt, factor: f32) {
        let camera = self.drawn();
        let zoom = (camera.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        let about = about.minus(self.origin());
        let offset = about.minus(about.minus(camera.offset).times(zoom / camera.zoom));
        self.move_to(Camera { offset, zoom });
    }

    pub(crate) fn centre(&self) -> Pt {
        let [x, y, w, h] = self.geometry.canvas;
        Pt::new(x + w / 2., y + h / 2.)
    }

    /// The whole graph in view, no larger than actual size, centred.
    fn fit(&mut self, [left, top, right, bottom]: [f32; 4]) {
        let (width, height) = (right - left, bottom - top);
        if width <= 0. || height <= 0. {
            return;
        }
        let [room_w, room_h] = room(self.geometry.canvas);
        let zoom = (room_w / width).min(room_h / height).clamp(MIN_ZOOM, 1.);
        let offset = Pt::new(
            CANVAS_PAD + (room_w - width * zoom) / 2. - left * zoom,
            CANVAS_TOP + (room_h - height * zoom).max(0.) / 2. - top * zoom,
        );
        self.move_to(Camera { offset, zoom });
    }
}

/// The canvas less its margins and the bottom toolbars, which a framed graph
/// keeps clear of.
fn room([_, _, w, h]: [f32; 4]) -> [f32; 2] {
    let toolbars = TOOLBAR_INSET + luma_ui::CONTROL_HEIGHT + 8.;
    [w - 2. * CANVAS_PAD, h - CANVAS_TOP - CANVAS_PAD - toolbars]
}

/// Where the camera rests until the view moves: the graph at actual size,
/// centred where it fits, and otherwise from its top, with the output's
/// side in view.
pub(crate) fn rest(canvas: [f32; 4], bounds: Option<[f32; 4]>) -> Camera {
    let [_, _, w, _] = canvas;
    let Some([left, top, right, bottom]) = bounds else {
        return Camera {
            offset: Pt::new(w / 2., CANVAS_TOP),
            zoom: 1.,
        };
    };
    let [room_w, room_h] = room(canvas);
    let (width, height) = (right - left, bottom - top);
    let x = if width <= room_w {
        CANVAS_PAD + (room_w - width) / 2. - left
    } else {
        w - CANVAS_PAD - right
    };
    let y = CANVAS_TOP + (room_h - height).max(0.) / 2. - top;
    Camera {
        offset: Pt::new(x, y),
        zoom: 1.,
    }
}

/// The camera the view draws with.
pub(crate) fn camera(state: &State, cards: &BTreeMap<String, Card>) -> Camera {
    state
        .camera
        .unwrap_or_else(|| rest(state.geometry.canvas, place::bounds(cards.values())))
}

/// A curve card shows its strip open when someone opened it, and at first
/// when nothing but its x is set.
pub(crate) fn curve_open(state: &State, graph: &ClipGraph, id: &str) -> bool {
    state.expanded.get(id).copied().unwrap_or_else(|| {
        graph
            .nodes
            .get(id)
            .is_some_and(|node| node.inputs.keys().all(|input| input == "x"))
    })
}

pub(crate) fn card_width(state: &State, graph: &ClipGraph, id: &str) -> f32 {
    if state.wide.contains(id) && curve_open(state, graph, id) {
        NODE_W_WIDE
    } else {
        NODE_W
    }
}

pub(crate) fn cards(state: &State, graph: &ClipGraph) -> BTreeMap<String, Card> {
    place::place(
        graph,
        &state.geometry.sizes,
        |id| card_width(state, graph, id),
        state.held.as_ref(),
    )
}

pub(crate) fn input_signal(graph: &ClipGraph, id: &str, input: &str) -> Option<Signal> {
    let input = input.split('#').next().unwrap_or(input);
    let node = graph.nodes.get(id)?;
    if node.kind == Kind::Value
        || definition(node.kind)
            .input(input)
            .is_some_and(|def| def.fixed)
    {
        return None;
    }
    Some(match edit::spec(graph, id, input)?.ty {
        // A math node's items are numbers, or values that multiply as
        // numbers do.
        Ty::Number | Ty::Values => Signal::Number,
        Ty::Vector => Signal::Vector,
        Ty::Color => Signal::Color,
        Ty::Points => Signal::Points,
        // A shuffle's time is a time node's wire, the one it gives a curve;
        // a press clock's button, a button's.
        Ty::Coordinate | Ty::Time | Ty::Button => Signal::Coordinate,
        Ty::Shape | Ty::Gradient => return None,
    })
}

pub(crate) fn output_signal(kind: Kind, value: Option<&str>) -> Signal {
    match kind {
        Kind::Control if value == Some("color") => Signal::Color,
        Kind::Time | Kind::Space | Kind::Random | Kind::Audio | Kind::Control | Kind::Button => {
            Signal::Coordinate
        }
        Kind::Mask => Signal::Number,
        Kind::Curve | Kind::Math | Kind::Value => match value {
            Some("vector") => Signal::Vector,
            Some("color") => Signal::Color,
            _ => Signal::Number,
        },
        _ => Signal::Points,
    }
}

pub(crate) fn source_signal(graph: &ClipGraph, drafts: &[Draft], from: &Source) -> Signal {
    match from {
        Source::Node(id) => graph.nodes.get(id).map_or(Signal::Number, |node| {
            output_signal(node.kind, graph.value_kind(id))
        }),
        Source::Draft(index) => drafts.get(*index).map_or(Signal::Number, |draft| {
            let kind = draft
                .settings
                .iter()
                .find(|(name, _)| *name == "kind")
                .map(|(_, value)| *value);
            output_signal(draft.kind, kind)
        }),
    }
}

pub(crate) fn fits(
    graph: &ClipGraph,
    drafts: &[Draft],
    from: &Source,
    id: &str,
    input: &str,
) -> bool {
    if input.contains('#') {
        return false;
    }
    match from {
        Source::Node(from) => edit::link_candidates(graph, id, input)
            .iter()
            .any(|c| c == from),
        Source::Draft(index) => drafts
            .get(*index)
            .is_some_and(|draft| edit::accepts(graph, id, input, draft.kind)),
    }
}

/// A wire leaves its output and enters its input level, on a cubic curve.
/// The same polyline is painted and hovered. In canvas points.
pub(crate) fn wire_path(from: Pt, to: Pt) -> Vec<Pt> {
    let reach = WIRE_REACH.max((to.x - from.x).abs() * WIRE_BEND);
    let (a, b) = (Pt::new(from.x + reach, from.y), Pt::new(to.x - reach, to.y));
    (0..=WIRE_STEPS)
        .map(|step| {
            let t = step as f32 / WIRE_STEPS as f32;
            let u = 1. - t;
            from.times(u * u * u)
                .plus(a.times(3. * u * u * t))
                .plus(b.times(3. * u * t * t))
                .plus(to.times(t * t * t))
        })
        .collect()
}

fn distance(from: Pt, to: Pt) -> f32 {
    (to.x - from.x).hypot(to.y - from.y)
}

fn segment_distance(at: Pt, a: Pt, b: Pt) -> f32 {
    let length = distance(a, b);
    if length == 0. {
        return distance(at, a);
    }
    let t = ((at.x - a.x) * (b.x - a.x) + (at.y - a.y) * (b.y - a.y)) / (length * length);
    distance(at, toward(a, b, t.clamp(0., 1.) * length))
}

fn toward(from: Pt, to: Pt, by: f32) -> Pt {
    let length = distance(from, to);
    if length == 0. {
        return from;
    }
    let t = by / length;
    Pt::new(from.x + (to.x - from.x) * t, from.y + (to.y - from.y) * t)
}

/// In canvas points.
fn snap_target(
    ends: &Ends,
    graph: &ClipGraph,
    drafts: &[Draft],
    from: &Source,
    at: Pt,
    reach: f32,
) -> Option<Port> {
    ends.inputs
        .iter()
        .filter(|((id, input), _)| fits(graph, drafts, from, id, input))
        .map(|(key, centre)| (key, distance(*centre, at)))
        .filter(|(_, near)| *near <= reach)
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(key, _)| key.clone())
}

/// In canvas points.
fn wire_at(ends: &Ends, graph: &ClipGraph, at: Pt, reach: f32) -> Option<Port> {
    links(graph)
        .into_iter()
        .filter_map(|(from, to)| {
            let start = ends.output(&Source::Node(from))?;
            let end = ends.input(&to)?;
            let near = wire_path(start, end)
                .windows(2)
                .map(|pair| segment_distance(at, pair[0], pair[1]))
                .fold(f32::MAX, f32::min);
            (near <= reach).then_some((to, near))
        })
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(to, _)| to)
}

pub(crate) fn canvas_of<'a>(host: &HostRef, s: &'a mut Luma) -> Option<&'a mut State> {
    host.sheet_mut(s).map(|sheet| &mut sheet.canvas)
}

/// The view is built again once the camera holds still, for what reads the
/// zoom in words; while it moves, nothing is built.
fn settle(host: &HostRef, s: &mut Luma) {
    let Some(canvas) = canvas_of(host, s) else {
        return;
    };
    canvas.settle += 1;
    let moved = canvas.settle;
    let host = host.clone();
    // Only the last move's wait builds the view.
    s.after_if(SETTLE, move |s: &mut Luma, _tx: &mut Tx| {
        canvas_of(&host, s).is_some_and(|canvas| canvas.settle == moved)
    });
}

/// A press on the bare canvas: a marquee from the primary button, a pan
/// from the middle one or with Alt.
pub(crate) fn ground_press(host: &HostRef, s: &mut Luma, at: Pt, pan: bool, extend: bool) {
    let Some(canvas) = canvas_of(host, s) else {
        return;
    };
    if pan {
        canvas.hold();
        canvas.gesture = Some(Gesture::Pan { last: at });
        return;
    }
    if !extend {
        canvas.selected.clear();
    }
    canvas.wire = canvas.hover.clone();
    canvas.gesture = Some(Gesture::Marquee {
        from: at,
        to: at,
        kept: canvas.selected.clone(),
    });
}

/// A press on a card's body: it joins the selection (Shift toggles it),
/// and a drag moves every selected card.
pub(crate) fn card_press(host: &HostRef, s: &mut Luma, id: &str, at: Pt, toggle: bool) {
    let Some(graph) = shown_graph(host, s) else {
        return;
    };
    let Some(canvas) = canvas_of(host, s) else {
        return;
    };
    canvas.wire = None;
    if toggle {
        if !canvas.selected.remove(id) {
            canvas.selected.insert(id.to_owned());
        }
    } else if !canvas.selected.contains(id) {
        canvas.selected = BTreeSet::from([id.to_owned()]);
    }
    if !canvas.selected.contains(id) {
        return;
    }
    canvas.hold();
    let held: BTreeMap<String, Pt> = cards(canvas, &graph)
        .into_iter()
        .map(|(id, card)| (id, card.at))
        .collect();
    let start = held
        .iter()
        .filter(|(id, _)| canvas.selected.contains(*id))
        .map(|(id, at)| (id.clone(), *at))
        .collect();
    canvas.held = Some(held);
    canvas.gesture = Some(Gesture::Move {
        from: at,
        start,
        by: Pt::default(),
        moved: false,
    });
}

pub(crate) fn draft_press(host: &HostRef, s: &mut Luma, index: usize, at: Pt) {
    let Some(canvas) = canvas_of(host, s) else {
        return;
    };
    let Some(draft) = canvas.drafts.get(index) else {
        return;
    };
    let start = draft.at;
    canvas.hold();
    canvas.selected.clear();
    canvas.gesture = Some(Gesture::MoveDraft {
        index,
        from: at,
        start,
        by: Pt::default(),
    });
}

pub(crate) fn wire_press(host: &HostRef, s: &mut Luma, from: Source, detach: Option<Port>, at: Pt) {
    if let Some(canvas) = canvas_of(host, s) {
        canvas.gesture = Some(Gesture::Wire {
            from,
            detach,
            at,
            snap: None,
        });
    }
}

/// Whether the view must be built again: a pan or a move only moves what is
/// drawn.
pub(crate) fn drag_move(host: &HostRef, s: &mut Luma, at: Pt) -> bool {
    let graph = shown_graph(host, s);
    let Some(canvas) = canvas_of(host, s) else {
        return false;
    };
    let zoom = canvas.drawn().zoom;
    match &mut canvas.gesture {
        Some(Gesture::Wire { from, .. }) => {
            let from = from.clone();
            let snap = graph.and_then(|graph| {
                let ends = Ends::of(canvas, &cards(canvas, &graph));
                let to = canvas.world(at);
                snap_target(&ends, &graph, &canvas.drafts, &from, to, SNAP / zoom)
            });
            if let Some(Gesture::Wire {
                at: to, snap: s, ..
            }) = &mut canvas.gesture
            {
                *to = at;
                *s = snap;
            }
            true
        }
        Some(Gesture::Pan { last }) => {
            let delta = at.minus(*last);
            *last = at;
            let camera = canvas.drawn();
            canvas.move_to(Camera {
                offset: camera.offset.plus(delta),
                ..camera
            });
            settle(host, s);
            false
        }
        Some(Gesture::Move {
            from, by, moved, ..
        }) => {
            *moved |= distance(*from, at) >= CLICK;
            if *moved {
                *by = at.minus(*from).times(1. / zoom).rounded();
                canvas.lens.carry(*by);
            }
            false
        }
        Some(Gesture::MoveDraft { from, by, .. }) => {
            *by = at.minus(*from).times(1. / zoom).rounded();
            canvas.lens.carry(*by);
            false
        }
        Some(Gesture::Marquee { from, to, kept }) => {
            *to = at;
            let (from, kept) = (*from, kept.clone());
            if let Some(graph) = graph {
                let (a, b) = (canvas.world(from), canvas.world(at));
                let met = cards(canvas, &graph)
                    .into_iter()
                    .filter(|(_, card)| card.meets(a, b))
                    .map(|(id, _)| id);
                canvas.selected = kept.into_iter().chain(met).collect();
            }
            true
        }
        None => false,
    }
}

pub(crate) fn hover(host: &HostRef, s: &mut Luma, at: Pt) -> bool {
    let Some(graph) = shown_graph(host, s) else {
        return false;
    };
    let Some(canvas) = canvas_of(host, s) else {
        return false;
    };
    canvas.pointer = Some(at);
    if canvas.gesture.is_some() {
        return false;
    }
    let ends = Ends::of(canvas, &cards(canvas, &graph));
    let reach = WIRE_HOVER / canvas.drawn().zoom;
    let hover = wire_at(&ends, &graph, canvas.world(at), reach);
    if hover == canvas.hover {
        return false;
    }
    canvas.hover = hover;
    true
}

pub(crate) fn unhover(host: &HostRef, s: &mut Luma) -> bool {
    canvas_of(host, s).is_some_and(|canvas| {
        canvas.pointer = None;
        canvas.hover.take().is_some()
    })
}

/// Moves only the camera: the caller builds nothing.
pub(crate) fn pan_by(host: &HostRef, s: &mut Luma, delta: Pt) {
    if let Some(canvas) = canvas_of(host, s) {
        let camera = canvas.drawn();
        canvas.move_to(Camera {
            offset: camera.offset.plus(delta),
            ..camera
        });
    }
    settle(host, s);
}

/// Moves only the camera: the caller builds nothing.
pub(crate) fn zoom(host: &HostRef, s: &mut Luma, about: Pt, factor: f32) {
    if let Some(canvas) = canvas_of(host, s) {
        canvas.zoom_about(about, factor);
    }
    settle(host, s);
}

pub(crate) fn key(host: &HostRef, s: &mut Luma, key: &str, tx: &mut Tx) -> bool {
    match key {
        "+" | "=" | "-" => {
            let factor = if key == "-" {
                1. / ZOOM_STEP
            } else {
                ZOOM_STEP
            };
            if let Some(canvas) = canvas_of(host, s) {
                let centre = canvas.centre();
                canvas.zoom_about(centre, factor);
            }
        }
        // Back to rest, framing the graph again.
        "0" => {
            if let Some(canvas) = canvas_of(host, s) {
                canvas.camera = None;
            }
        }
        "add" => {
            let at =
                canvas_of(host, s).map(|canvas| canvas.pointer.unwrap_or_else(|| canvas.centre()));
            if let Some(at) = at {
                crate::add::open(host, s, at);
            }
        }
        "fit" => {
            let Some(graph) = shown_graph(host, s) else {
                return false;
            };
            if let Some(canvas) = canvas_of(host, s) {
                let cards = cards(canvas, &graph);
                if let Some(bounds) = place::bounds(cards.values()) {
                    canvas.fit(bounds);
                }
            }
        }
        "delete" | "backspace" => {
            let (selected, wire) = canvas_of(host, s)
                .map(|canvas| (canvas.selected.clone(), canvas.wire.clone()))
                .unwrap_or_default();
            if !selected.is_empty() {
                for id in &selected {
                    delete_node(host, s, id, tx);
                }
                return true;
            }
            match wire {
                // The input goes back to its last value, as a wire dragged
                // off it and dropped on nothing does.
                Some((id, input)) => {
                    if let Some(canvas) = canvas_of(host, s) {
                        canvas.wire = None;
                    }
                    // An undo may have taken the wire out since the pick.
                    let wired = shown_graph(host, s).is_some_and(|graph| {
                        links(&graph)
                            .iter()
                            .any(|(_, to)| *to == (id.clone(), input.clone()))
                    });
                    if wired {
                        pick(host, s, &id, &input, Pick::Value, tx);
                    }
                }
                None => return false,
            }
        }
        "escape" => {
            return canvas_of(host, s).is_some_and(|canvas| {
                canvas.cancel()
                    || canvas.adding.take().is_some()
                    || !std::mem::take(&mut canvas.selected).is_empty()
                    || canvas.wire.take().is_some()
            });
        }
        _ => return false,
    }
    true
}

pub(crate) fn release(host: &HostRef, s: &mut Luma, at: Pt, tx: &mut Tx) {
    let Some(canvas) = canvas_of(host, s) else {
        return;
    };
    let Some(gesture) = canvas.gesture.take() else {
        return;
    };
    match gesture {
        Gesture::Wire {
            from, detach, snap, ..
        } => release_wire(host, s, from, detach, snap, at, tx),
        Gesture::Move {
            start,
            by,
            moved: true,
            ..
        } => {
            canvas.lens.carry(Pt::default());
            // Every card keeps the place it was drawn in.
            let Some(mut places) = canvas.held.take() else {
                return;
            };
            for (id, at) in start {
                places.insert(id, at.plus(by).rounded());
            }
            store_places(host, s, places, tx);
        }
        Gesture::Move { moved: false, .. } => canvas.held = None,
        Gesture::MoveDraft {
            index, start, by, ..
        } => {
            canvas.lens.carry(Pt::default());
            if let Some(draft) = canvas.drafts.get_mut(index) {
                draft.at = start.plus(by).rounded();
            }
        }
        Gesture::Pan { .. } | Gesture::Marquee { .. } => {}
    }
}

fn release_wire(
    host: &HostRef,
    s: &mut Luma,
    from: Source,
    detach: Option<Port>,
    snap: Option<Port>,
    at: Pt,
    tx: &mut Tx,
) {
    let Some(graph) = shown_graph(host, s) else {
        return;
    };
    let Some(canvas) = canvas_of(host, s) else {
        return;
    };
    let ends = Ends::of(canvas, &cards(canvas, &graph));
    let (at, zoom) = (canvas.world(at), canvas.drawn().zoom);
    // A port's ring, and never less than its size on screen.
    let reach = PORT * (1. / zoom).max(1.);
    let under = ends
        .inputs
        .iter()
        .filter(|(key, _)| !key.1.contains('#'))
        .map(|(key, centre)| (key.clone(), distance(*centre, at)))
        .filter(|(_, near)| *near <= reach)
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(key, _)| key);
    let target = snap.or(under);
    let drafts = canvas.drafts.clone();
    match target {
        Some((id, input)) if fits(&graph, &drafts, &from, &id, &input) => {
            connect(host, s, &from, &drafts, &id, &input, detach, tx);
        }
        Some(target) if Some(&target) == detach.as_ref() => {}
        Some((id, input)) => {
            let what = match &from {
                Source::Node(from) => edit::label(&graph, from),
                Source::Draft(index) => drafts[*index].kind.label().to_owned(),
            };
            let into = format!(
                "{} {}",
                edit::label(&graph, &id),
                input_label(&input).to_lowercase()
            );
            with_sheet(host, s, |sheet| {
                sheet.error = Some(format!("{what} cannot feed {into}"));
            });
        }
        None => {
            if let Some((id, input)) = detach {
                pick(host, s, &id, &input, Pick::Value, tx);
            }
        }
    }
}

/// Every card's place, so a graph nobody had arranged keeps the picture it
/// had when one card moved.
fn store_places(host: &HostRef, s: &mut Luma, places: BTreeMap<String, Pt>, tx: &mut Tx) {
    crate::graph_live(host, s, tx, |graph| {
        for (id, at) in &places {
            if let Some(node) = graph.nodes.get_mut(id) {
                node.at = Some([f64::from(at.x), f64::from(at.y)]);
            }
        }
    });
}

/// A draft joins the graph as the node its kind adds, with its settings,
/// where the draft was.
#[allow(clippy::too_many_arguments)]
fn connect(
    host: &HostRef,
    s: &mut Luma,
    from: &Source,
    drafts: &[Draft],
    id: &str,
    input: &str,
    detach: Option<Port>,
    tx: &mut Tx,
) {
    let key = (id.to_owned(), input.to_owned());
    let last = host
        .sheet(s)
        .map(|sheet| sheet.last.clone())
        .unwrap_or_default();
    let mut held: Option<Input> = None;
    let held_out = &mut held;
    let draft = match from {
        Source::Draft(index) => drafts.get(*index).map(|draft| (*index, draft.clone())),
        Source::Node(_) => None,
    };
    crate::graph_live(host, s, tx, |graph| {
        *held_out = graph
            .nodes
            .get(id)
            .and_then(|node| node.inputs.get(input))
            .filter(|value| !matches!(value, Input::Wire(_) | Input::List(_)))
            .cloned();
        match (from, &draft) {
            (Source::Node(from), _) => edit::link(graph, id, input, from),
            (Source::Draft(_), Some((_, draft))) => {
                let before: BTreeSet<String> = graph.nodes.keys().cloned().collect();
                edit::attach(graph, id, input, draft.kind);
                let added = graph
                    .nodes
                    .iter()
                    .find(|(at, node)| !before.contains(*at) && node.kind == draft.kind)
                    .map(|(at, _)| at.clone());
                if let Some(added) = added {
                    for (name, value) in draft.settings {
                        edit::set_setting(graph, &added, name, value);
                    }
                    if let Some(node) = graph.nodes.get_mut(&added) {
                        node.at = Some([f64::from(draft.at.x), f64::from(draft.at.y)]);
                    }
                }
            }
            (Source::Draft(_), None) => {}
        }
        if let Some((at, name)) = &detach {
            let back = restore(graph, at, name, last.get(&(at.clone(), name.clone())));
            edit::set_input(graph, at, name, back);
        }
    });
    let linked = host
        .subject(s)
        .and_then(|subject| subject.graph.nodes.get(id)?.inputs.get(input).cloned())
        .is_some_and(|held| held.sources().next().is_some());
    if !linked {
        return;
    }
    with_sheet(host, s, |sheet| {
        if let Some(value) = held {
            sheet.last.insert(key, value);
        }
        if let Some((index, _)) = draft {
            if index < sheet.canvas.drafts.len() {
                sheet.canvas.drafts.remove(index);
            }
        }
    });
}

pub(crate) fn rename_start(
    host: &HostRef,
    s: &mut Luma,
    id: &str,
    setting: Option<&str>,
    tx: &mut Tx,
) {
    let (placeholder, text) = match setting {
        Some(name) => {
            let value = shown_graph(host, s)
                .and_then(|graph| graph.nodes.get(id)?.setting(name).map(str::to_owned))
                .unwrap_or_default();
            (crate::sentence_case(name), value)
        }
        None => ("Node name".to_owned(), id.to_owned()),
    };
    let mut field = luma_ui::text_input::TextInput::search(placeholder);
    field.set_text(text);
    let key = rename_key(id, setting);
    with_sheet(host, s, |sheet| {
        let canvas = &mut sheet.canvas;
        canvas.rename_error = None;
        canvas.rename = Some(Rename {
            id: id.to_owned(),
            setting: setting.map(str::to_owned),
        });
        canvas.rename_field = field;
    });
    tx.focus(key, false);
}

pub(crate) fn rename_key(id: &str, setting: Option<&str>) -> String {
    match setting {
        Some(name) => format!("arrange-sheet/setting/{id}/{name}"),
        None => format!("arrange-sheet/rename/{id}"),
    }
}

/// Not the `ClipGraph` key context: each host wraps the sheet in an element
/// keyed with it, and focus by key would land on that wrapper, out of reach
/// of the canvas's keys.
pub(crate) const CANVAS_KEY: &str = "arrange-sheet/canvas";

/// `refocus` gives the canvas the keyboard back, when a key ended it; on a
/// blur, focus has already gone where the person sent it.
pub(crate) fn rename_finish(host: &HostRef, s: &mut Luma, save: bool, refocus: bool, tx: &mut Tx) {
    let Some((rename, typed)) = canvas_of(host, s).and_then(|canvas| {
        let typed = canvas.rename_field.text().trim().to_owned();
        Some((canvas.rename.take()?, typed))
    }) else {
        return;
    };
    if refocus {
        tx.focus(CANVAS_KEY, false);
    }
    if let Some(name) = rename.setting {
        if save {
            set_text_setting(host, s, rename.id, name, typed, tx);
        }
        return;
    }
    let (from, to) = (rename.id, typed);
    if !save || to == from {
        return;
    }
    let Some(mut graph) = shown_graph(host, s) else {
        return;
    };
    if let Err(error) = edit::rename(&mut graph, &from, &to) {
        with_sheet(host, s, |sheet| {
            sheet.canvas.rename_error = Some((from, error));
        });
        return;
    }
    crate::graph_live(host, s, tx, |graph| {
        // Checked above on the primary clip; the others share its shape.
        let _ = edit::rename(graph, &from, &to);
    });
    let renamed = shown_graph(host, s).is_some_and(|graph| graph.nodes.contains_key(&to));
    if !renamed {
        return;
    }
    with_sheet(host, s, |sheet| {
        sheet.last = std::mem::take(&mut sheet.last)
            .into_iter()
            .map(|((at, input), value)| {
                let at = if at == from { to.clone() } else { at };
                ((at, input), value)
            })
            .collect();
        sheet.open = None;
        let canvas = &mut sheet.canvas;
        let moves = |set: &mut BTreeSet<String>| {
            if set.remove(&from) {
                set.insert(to.clone());
            }
        };
        moves(&mut canvas.selected);
        moves(&mut canvas.wide);
        moves(&mut canvas.defaults);
        if let Some(open) = canvas.expanded.remove(&from) {
            canvas.expanded.insert(to.clone(), open);
        }
        if let Some(size) = canvas.geometry.sizes.remove(&from) {
            canvas.geometry.sizes.insert(to.clone(), size);
        }
        canvas.hover = None;
    });
}

fn set_text_setting(
    host: &HostRef,
    s: &mut Luma,
    id: String,
    name: String,
    value: String,
    tx: &mut Tx,
) {
    let Some(mut graph) = shown_graph(host, s) else {
        return;
    };
    if graph.nodes.get(&id).and_then(|node| node.setting(&name)) == Some(value.as_str()) {
        return;
    }
    edit::set_setting(&mut graph, &id, &name, &value);
    if let Err(error) = graph.check() {
        with_sheet(host, s, |sheet| {
            sheet.canvas.rename_error = Some((id, error.0));
        });
        return;
    }
    crate::graph_live(host, s, tx, move |graph| {
        edit::set_setting(graph, &id, &name, &value)
    });
}

/// The output stays: a graph has exactly one.
pub(crate) fn delete_node(host: &HostRef, s: &mut Luma, id: &str, tx: &mut Tx) {
    let output = shown_graph(host, s)
        .and_then(|graph| graph.nodes.get(id).map(|node| node.kind.is_output()))
        .unwrap_or(true);
    if output {
        return;
    }
    let last = host
        .sheet(s)
        .map(|sheet| sheet.last.clone())
        .unwrap_or_default();
    crate::graph_live(host, s, tx, |graph| {
        edit::delete(graph, id, |graph, at, name| {
            restore(graph, at, name, last.get(&(at.to_owned(), name.to_owned())))
        });
    });
    with_sheet(host, s, |sheet| {
        sheet.canvas.selected.remove(id);
    });
}

pub(crate) fn pick(host: &HostRef, s: &mut Luma, id: &str, input: &str, pick: Pick, tx: &mut Tx) {
    let key = (id.to_owned(), input.to_owned());
    let last = host
        .sheet(s)
        .and_then(|sheet| sheet.last.get(&key).cloned());
    let (at, name) = key.clone();
    let mut held = None;
    let held_out = &mut held;
    crate::graph_live(host, s, tx, |graph| match &pick {
        Pick::Value => {
            let back = restore(graph, &at, &name, last.as_ref());
            let wired = graph.nodes[&at]
                .inputs
                .get(&name)
                .is_some_and(|v| matches!(v, Input::Wire(_)));
            if wired || graph.nodes[&at].inputs.get(&name).is_none() {
                edit::set_input(graph, &at, &name, back);
            }
        }
        Pick::Empty => edit::set_input(graph, &at, &name, None),
        Pick::Promote(kind) => {
            if let Some(value) = edit::promote(graph, &at, &name, *kind) {
                *held_out = Some(value);
            }
        }
        Pick::Insert(kind) => edit::insert(graph, &at, &name, *kind),
        Pick::Coordinate(kind) => edit::recoordinate(graph, &at, *kind),
        Pick::Multiply => {
            *held_out = graph.nodes[&at]
                .inputs
                .get(&name)
                .filter(|held| !matches!(held, Input::Wire(_)))
                .cloned();
            edit::multiply(graph, &at, &name);
        }
    });
    if let Some(value) = held {
        with_sheet(host, s, |sheet| {
            sheet.last.insert(key, value);
        });
    }
}

pub(crate) fn link(host: &HostRef, s: &mut Luma, id: &str, input: &str, target: &str, tx: &mut Tx) {
    let mut held = None;
    let held_out = &mut held;
    crate::graph_live(host, s, tx, |graph| {
        *held_out = graph
            .nodes
            .get(id)
            .and_then(|node| node.inputs.get(input))
            .filter(|value| !matches!(value, Input::Wire(_) | Input::List(_)))
            .cloned();
        edit::link(graph, id, input, target);
    });
    if let Some(value) = held {
        let key = (id.to_owned(), input.to_owned());
        with_sheet(host, s, |sheet| {
            sheet.last.insert(key, value);
        });
    }
}
