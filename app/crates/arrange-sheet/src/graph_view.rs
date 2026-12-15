//! The graph as a canvas of node cards on a dotted ground. A card is a
//! header (its node's colour, name and family) over its output and one row
//! per input: a value types or scrubs in a field that carries its label, a
//! wired input names its source. Every input has a port at the card's left
//! edge, the output one at its right; a click on an input's port or a right
//! click on its row lists what else can feed it.

use std::collections::BTreeMap;

use luma_core::Luma;
use luma_patterns as p;
use luma_patterns::clip_graph::{ClipGraph, Input, Kind, Node, definition};
use luma_ui::Borders as _;
use luma_ui::arg::strip::{self, StripValue};
use luma_ui::float;
use luma_ui::icons::IconName;
use luma_ui::ladder::{self, Signal};
use luma_ui::node::{AgentNode as _, Role};
use luma_ui::text_input::Event as FieldEvent;
use luma_ui::{CONTROL_HEIGHT, Enabled, fonts, glass, icon_button};
use rune::{
    Color, Cx, El, Key, KeyEvent, Phase, Shape, Tx, canvas_with, canvas_with_live, col, el, row,
    text,
};

use crate::add;
use crate::canvas::{
    self, CANVAS_KEY, Draft, Gesture, NODE_PAD, PIXELS_PER_LINE, PORT, Port, Pt, Source,
    TOOLBAR_INSET, WIRE_WIDTH, ZOOM_PER_PIXEL, source_signal, wire_path,
};
use crate::edit::{self, Ty};
use crate::graph::{
    self, Controls, Field, PLOT_H, VECTOR_GAP, chip, clock_of, coordinate, curve_summary,
    curve_value, describe, field_name, heads_of, input_label, item_key, links, menu_key, op_symbol,
    port_name, visible,
};
use crate::place::Card;
use crate::view::{menu_visibility, toggle_menu, words};
use crate::{HostRef, Menu, State, graph_live, sentence_case, sheet_of, with_sheet};

/// The layer the camera moves and scales.
const WORLD_KEY: &str = "arrange-sheet/world";
const ROW_GAP: f32 = 8.;
const HEADER_H: f32 = 34.;
/// The ground's dots at zoom 1, with a faint line every `MAJOR` of them.
/// Zoomed out, the dots thin out by halves until they are `GRID_MIN` apart.
const GRID: f32 = 40.;
const GRID_MIN: f32 = 16.;
const MAJOR: usize = 5;
const DOT: f32 = 8.;
const LABEL: f32 = 12.;
/// How far a scrub moves a value per point of travel, by its unit.
fn scrub_step(unit: Option<&str>) -> f64 {
    match unit {
        Some("%") => 0.5,
        Some("beats") => 0.05,
        Some("°") => 1.,
        Some("m") => 0.01,
        Some("Hz") => 1.,
        Some("pt") => 0.25,
        _ => 0.01,
    }
}

struct Ctx<'a> {
    host: &'a HostRef,
    s: &'a Luma,
    sheet: &'a State,
    controls: &'a Controls,
    graph: &'a ClipGraph,
    /// Where each card is placed.
    cards: BTreeMap<String, Card>,
}

fn lens_field<T: 'static>(
    host: &HostRef,
    id: &str,
    key: &str,
    pick: impl Fn(&mut Field) -> Option<&mut T> + Clone + 'static,
    spare: fn(&mut graph::Spares) -> &mut T,
) -> impl Fn(&mut Luma) -> &mut T + Clone + 'static {
    let (host, at) = (host.clone(), (id.to_owned(), key.to_owned()));
    move |s: &mut Luma| {
        let sheet = sheet_of(&host, s);
        if field_at(sheet, &at).and_then(|f| pick(f)).is_some() {
            pick(field_at(sheet, &at).expect("checked above")).expect("checked above")
        } else {
            spare(&mut sheet.spares)
        }
    }
}

fn field_at<'a>(sheet: &'a mut State, at: &(String, String)) -> Option<&'a mut Field> {
    sheet
        .built
        .as_mut()
        .and_then(|built| built.controls.as_mut())
        .and_then(|controls| controls.fields.get_mut(at))
}

pub(crate) fn editor(
    host: &HostRef,
    s: &Luma,
    _cx: &mut Cx<Luma>,
    sheet: &State,
    controls: &Controls,
    graph: &ClipGraph,
) -> El {
    let cx = Ctx {
        host,
        s,
        sheet,
        controls,
        graph,
        cards: canvas::cards(&sheet.canvas, graph),
    };
    view(&cx)
}

fn view(cx: &Ctx) -> El {
    let state = &cx.sheet.canvas;
    let cards = &cx.cards;
    state.lens.show(canvas::camera(state, cards));
    let ends = canvas::Ends::of(state, cards);
    // Laid out at actual size from the canvas's top left; the camera moves
    // and scales the whole layer as it is drawn.
    let mut world = el()
        .key(WORLD_KEY)
        .absolute(0., 0.)
        .w_full()
        .h_full()
        .origin(0., 0.)
        .live_offset(&state.lens.offset)
        .live_scale(&state.lens.zoom)
        .child(wires(cx, &ends));
    let mut order: Vec<&String> = cards.keys().collect();
    // Selected cards draw over the rest.
    order.sort_by_key(|id| state.selected.contains(*id));
    // A move draws the cards it carries away from their places until it
    // places them.
    let carry = |card: El, source: Source| {
        if state.carries(&source) {
            card.live_offset(&state.lens.carried)
        } else {
            card
        }
    };
    for id in order {
        let at = cards[id].at;
        // Keyed, so a card keeps its place in the tree, and its focus and
        // click runs, when the selection draws it last.
        let card = el()
            .key(format!("arrange-sheet/at/{id}"))
            .absolute(at.x, at.y)
            .child(node_card(cx, id));
        world = world.child(carry(card, Source::Node(id.clone())));
    }
    for (index, draft) in state.drafts.iter().enumerate() {
        let card = el()
            .key(format!("arrange-sheet/at-draft/{index}"))
            .absolute(draft.at.x, draft.at.y)
            .child(draft_card(cx, index, draft));
        world = world.child(carry(card, Source::Draft(index)));
    }
    let host = cx.host;
    let (measured, keys, pressed, moved, left, wheeled, pinched, menu) = (
        host.clone(),
        host.clone(),
        host.clone(),
        host.clone(),
        host.clone(),
        host.clone(),
        host.clone(),
        host.clone(),
    );
    let mut root = el()
        .key(CANVAS_KEY)
        .focusable(true)
        .no_focus_ring()
        .grow(1.)
        .min_h(0.)
        .w_full()
        .clip_soft(0.)
        .fill(ladder::background())
        .on_layout(move |s: &mut Luma, rect: [f32; 4]| {
            with_sheet(&measured, s, |sheet| sheet.canvas.geometry.canvas = rect);
        })
        .on_key(move |s: &mut Luma, event: &KeyEvent, tx: &mut Tx| {
            let key = match &event.key {
                // Shift+A, as node editors have it.
                Key::Text(text) if event.mods.shift && text.eq_ignore_ascii_case("a") => "add",
                Key::Text(text) if !event.mods.cmd && !event.mods.ctrl => text.as_str(),
                Key::Delete => "delete",
                Key::Backspace => "backspace",
                Key::Escape => "escape",
                _ => return false,
            };
            canvas::key(&keys, s, key, tx)
        })
        .pointer_buttons([rune::PointerButton::Middle])
        .on_drag(move |s: &mut Luma, drag: &mut rune::Drag, tx: &mut Tx| {
            let [x, y] = drag.window_point();
            let at = Pt::new(x, y);
            match drag.phase {
                Phase::Down => {
                    let mods = drag.press_mods();
                    let pan = tx.button() == rune::PointerButton::Middle || mods.alt;
                    canvas::ground_press(&pressed, s, at, pan, mods.shift);
                    tx.focus(CANVAS_KEY, false);
                }
                Phase::Move => moved_only(canvas::drag_move(&pressed, s, at), tx),
                Phase::Up if drag.cancelled() => cancel(&pressed, s),
                Phase::Up => canvas::release(&pressed, s, at, tx),
            }
        })
        .on_pointer_move_local(
            move |s: &mut Luma, event: rune::PointerEvent, tx: &mut Tx| {
                if !canvas::hover(&moved, s, Pt::new(event.window_x, event.window_y)) {
                    tx.live_only();
                }
            },
        )
        .on_hover_change(move |s: &mut Luma, over: bool, tx: &mut Tx| {
            if over || !canvas::unhover(&left, s) {
                tx.live_only();
            }
        })
        // The camera moves; nothing is built.
        .on_wheel(move |s: &mut Luma, wheel: rune::WheelEvent, tx: &mut Tx| {
            let Some(origin) = origin(&wheeled, s) else {
                return false;
            };
            let at = Pt::new(origin.x + wheel.x, origin.y + wheel.y);
            if wheel.precise && (wheel.mods.ctrl || wheel.mods.cmd) {
                // Some platforms deliver a pinch as a scroll with Ctrl.
                canvas::zoom(&wheeled, s, at, (wheel.dy * ZOOM_PER_PIXEL).exp());
            } else if wheel.precise {
                canvas::pan_by(&wheeled, s, Pt::new(wheel.dx, wheel.dy));
            } else if wheel.mods.shift {
                canvas::pan_by(&wheeled, s, Pt::new(wheel.dy, 0.));
            } else {
                let lines = wheel.dy / PIXELS_PER_LINE;
                let factor = (lines * PIXELS_PER_LINE * ZOOM_PER_PIXEL).exp();
                canvas::zoom(&wheeled, s, at, factor);
            }
            tx.live_only();
            true
        })
        .on_magnify(
            move |s: &mut Luma, pinch: rune::MagnifyEvent, tx: &mut Tx| {
                let Some(origin) = origin(&pinched, s) else {
                    return false;
                };
                let at = Pt::new(origin.x + pinch.x, origin.y + pinch.y);
                canvas::zoom(&pinched, s, at, 1. + pinch.delta);
                tx.live_only();
                true
            },
        )
        .on_secondary_press(move |s: &mut Luma, at: rune::PointerPress, _tx: &mut Tx| {
            add::open(&menu, s, Pt::new(at.x, at.y));
        })
        .child(grid(&state.lens))
        .child(world);
    if let Some(marquee) = marquee(cx) {
        root = root.child(marquee);
    }
    root = root.child(toolbar(cx)).child(legend());
    if let Some(adding) = &state.adding {
        float::mount(add::view(cx.host, adding));
    }
    if let Some(menu) = card_menu(cx) {
        float::mount(menu);
    }
    if let Some(menu) = port_menu(cx) {
        float::mount(menu);
    }
    root.agent_node(Role::Card, "Graph canvas")
}

fn origin(host: &HostRef, s: &Luma) -> Option<Pt> {
    let [x, y, _, _] = host.sheet(s)?.canvas.geometry.canvas;
    Some(Pt::new(x, y))
}

/// A move that changed only the camera builds nothing.
fn moved_only(rebuild: bool, tx: &mut Tx) {
    if !rebuild {
        tx.live_only();
    }
}

fn cancel(host: &HostRef, s: &mut Luma) {
    with_sheet(host, s, |sheet| {
        sheet.canvas.cancel();
    });
}

#[derive(Clone, Copy, PartialEq)]
enum Tone {
    Rest,
    Lit,
    Faint,
}

fn lighten(color: Color, by: f32) -> Color {
    let lift = |c: f32| (c + by * (1. - c)).min(0.95);
    Color {
        r: lift(color.r),
        g: lift(color.g),
        b: lift(color.b),
        a: color.a,
    }
}

fn alpha(color: Color, a: f32) -> Color {
    Color { a, ..color }
}

/// A port is a dot in its signal's colour, ringed in the card's so it
/// stands off the card's edge. It reports its centre when laid out, which is
/// where the wires meet it and what a drop is measured against.
fn ring(signal: Signal, tone: Tone, record: impl Fn(&mut Luma, Pt) -> bool + 'static) -> El {
    let mut dot = ladder::signal(signal);
    match tone {
        Tone::Faint => dot.a = 0.25,
        Tone::Lit => dot = lighten(dot, 0.12),
        Tone::Rest => {}
    }
    let size = if tone == Tone::Lit { PORT + 2. } else { PORT };
    luma_ui::instant_paint(el())
        .size(size, size)
        .radius(size / 2.)
        .border_all(2., ladder::stripe())
        .fill(dot)
        .on_layout_tx(move |s: &mut Luma, [x, y, w, h]: [f32; 4], tx: &mut Tx| {
            if !record(s, Pt::new(x + w / 2., y + h / 2.)) {
                tx.live_only();
            }
        })
}

/// Records where a port sits on its card, whose top left is `card`, from
/// where the port was laid out; whether that is news.
fn record_port<K: Ord + Clone + 'static>(
    host: &HostRef,
    card: Pt,
    key: K,
    ports: fn(&mut canvas::Geometry) -> &mut BTreeMap<K, Pt>,
) -> impl Fn(&mut Luma, Pt) -> bool + 'static {
    let host = host.clone();
    move |s: &mut Luma, at: Pt| {
        canvas::canvas_of(&host, s).is_some_and(|canvas| {
            let on = canvas.laid_out(at).minus(card);
            let ports = ports(&mut canvas.geometry);
            let moved = canvas::port_moved(ports.get(&key).copied(), on);
            if moved {
                ports.insert(key.clone(), on);
            }
            moved
        })
    }
}

fn wire_drag(
    host: &HostRef,
    from: Source,
    detach: Option<Port>,
) -> impl Fn(&mut Luma, &mut rune::Drag, &mut Tx) + 'static {
    let host = host.clone();
    move |s: &mut Luma, drag: &mut rune::Drag, tx: &mut Tx| {
        let [x, y] = drag.window_point();
        let at = Pt::new(x, y);
        match drag.phase {
            Phase::Down => {
                canvas::wire_press(&host, s, from.clone(), detach.clone(), at);
                tx.focus(CANVAS_KEY, false);
            }
            Phase::Move => moved_only(canvas::drag_move(&host, s, at), tx),
            Phase::Up if drag.cancelled() => cancel(&host, s),
            Phase::Up => canvas::release(&host, s, at, tx),
        }
    }
}

/// A wired port drags its wire off; a bare one, clicked, lists what can
/// feed it.
fn input_port(cx: &Ctx, id: &str, input: &str) -> Option<El> {
    let signal = canvas::input_signal(cx.graph, id, input)?;
    let state = &cx.sheet.canvas;
    let key: Port = (id.to_owned(), input.to_owned());
    let inputs = &cx.graph.nodes[id].inputs;
    let held = match input.split_once('#') {
        Some((list, index)) => match inputs.get(list) {
            Some(Input::List(items)) => index.parse::<usize>().ok().and_then(|i| items.get(i)),
            _ => None,
        },
        None => inputs.get(input),
    };
    let source = held
        .filter(|_| !input.contains('#'))
        .and_then(Input::source)
        .map(str::to_owned);
    let tone = match (&state.gesture, state.dragging()) {
        (Some(Gesture::Wire { snap, .. }), _) if snap.as_ref() == Some(&key) => Tone::Lit,
        (_, Some((from, _))) if canvas::fits(cx.graph, &state.drafts, from, id, input) => {
            Tone::Rest
        }
        (_, Some(_)) => Tone::Faint,
        _ if state.hover.as_ref() == Some(&key) => Tone::Lit,
        _ => Tone::Rest,
    };
    let label = format!("{} {} port", edit::label(cx.graph, id), port_name(input));
    let card = cx.cards.get(id).map(|card| card.at).unwrap_or_default();
    let record = record_port(cx.host, card, key.clone(), |geometry| &mut geometry.inputs);
    let port = ring(signal, tone, record)
        .key(format!("arrange-sheet/port/{id}/{input}"))
        .cursor(rune::Cursor::Pointer);
    let port = match source {
        Some(source) => port.on_drag(wire_drag(cx.host, Source::Node(source), Some(key))),
        None if !input.contains('#') => {
            let host = cx.host.clone();
            port.on_press_tx(move |s: &mut Luma, _tx: &mut Tx| {
                let at = canvas::canvas_of(&host, s).map(|canvas| {
                    let on = canvas
                        .geometry
                        .inputs
                        .get(&key)
                        .copied()
                        .unwrap_or_default();
                    canvas.screen(card.plus(on))
                });
                open_port_menu(&host, s, key.clone(), at.unwrap_or_default());
            })
        }
        None => port,
    };
    Some(port.agent_node(Role::Button, label))
}

fn open_port_menu(host: &HostRef, s: &mut Luma, port: Port, at: Pt) {
    if let Some(canvas) = canvas::canvas_of(host, s) {
        canvas.adding = None;
        canvas.card_menu = None;
        canvas.port_menu = Some((port, at));
    }
}

fn output_port(cx: &Ctx, from: Source, label: &str) -> El {
    let state = &cx.sheet.canvas;
    let hovered = state.hover.as_ref().is_some_and(|(id, input)| {
        matches!(&from, Source::Node(node)
            if cx.graph.nodes.get(id).and_then(|n| n.inputs.get(input.split('#').next().unwrap_or(input)))
                .is_some_and(|held| held.sources().any(|source| source == node)))
    });
    let tone = match state.dragging() {
        Some((dragged, _)) if *dragged == from => Tone::Lit,
        Some(_) => Tone::Faint,
        None if hovered => Tone::Lit,
        None => Tone::Rest,
    };
    let signal = source_signal(cx.graph, &state.drafts, &from);
    let (key, record) = match &from {
        Source::Node(id) => {
            let card = cx.cards.get(id).map(|card| card.at).unwrap_or_default();
            let record = record_port(cx.host, card, id.clone(), |geometry| &mut geometry.outputs);
            (
                format!("arrange-sheet/out/{id}"),
                Box::new(record) as Box<dyn Fn(&mut Luma, Pt) -> bool>,
            )
        }
        Source::Draft(index) => {
            let card = state
                .drafts
                .get(*index)
                .map(|draft| draft.at)
                .unwrap_or_default();
            let record = record_port(cx.host, card, *index, |geometry| &mut geometry.drafts);
            (
                format!("arrange-sheet/out-draft/{index}"),
                Box::new(record) as Box<dyn Fn(&mut Luma, Pt) -> bool>,
            )
        }
    };
    ring(signal, tone, record)
        .key(key)
        .cursor(rune::Cursor::Pointer)
        .on_drag(wire_drag(cx.host, from, None))
        .agent_node(Role::Button, format!("{label} output port"))
}

/// An input's port, centred on the card's left edge level with the row's
/// first line.
fn port_slot(port: El) -> El {
    el().absolute(-NODE_PAD - PORT / 2., (CONTROL_HEIGHT - PORT) / 2.)
        .child(port)
}

/// A card is a header band over a body of rows, lifted off the ground by a
/// shadow. Its outline is drawn over both, so the header's fill does not
/// cover it; a selected card's is the accent, with a glow.
fn plate(width: f32, selected: bool, header: El, rows: Vec<El>) -> El {
    let corner = luma_ui::radius::CARD;
    let mut card = luma_ui::instant_paint(col())
        .w(width)
        .radius(corner)
        .fill(ladder::stripe())
        .shadow(4., 14., glass::scrim(0.22))
        .child(header);
    if !rows.is_empty() {
        card = card.child(
            rows.into_iter().fold(
                col()
                    .w_full()
                    .gap(ROW_GAP)
                    .px(NODE_PAD)
                    .pt(NODE_PAD - 2.)
                    .pb(NODE_PAD),
                El::child,
            ),
        );
    }
    let rim = el()
        .pin(Some(0.), Some(0.), Some(0.), Some(0.))
        .radius(corner);
    let rim = if selected {
        rim.border_all(1.5, ladder::primary())
            .shadow(0., 12., alpha(ladder::primary(), 0.25))
    } else {
        rim.border_all(1., glass::hairline(0.09))
    };
    card.child(rim)
}

/// The dot is the colour of what the node gives, the word on the right its
/// family, as the add menu sorts them.
fn header(mark: Color, title: El, family: &str, buttons: Vec<El>) -> El {
    let corner = luma_ui::radius::CARD;
    let line = row()
        .w_full()
        .h(HEADER_H)
        .items_center()
        .gap(8.)
        .pl(NODE_PAD)
        .pr(NODE_PAD - 4.)
        .corners([corner, corner, 0., 0.])
        .fill(ladder::apex())
        .border_sides([0., 0., 1., 0.], glass::hairline(0.06))
        .child(el().size(DOT, DOT).radius(DOT / 2.).fill(mark))
        .child(el().grow(1.).min_w(0.).child(title));
    buttons.into_iter().fold(line, El::child).child(
        text(family)
            .font(fonts::mono(11., fonts::REGULAR))
            .color(ladder::muted_foreground()),
    )
}

fn title_text(label: &str) -> El {
    words(label, 13., fonts::SEMIBOLD, ladder::foreground()).truncate()
}

/// The node's one output, named by what it carries, at the card's right edge.
fn output_row(port: El, signal: Signal) -> El {
    row()
        .w_full()
        .h(CONTROL_HEIGHT)
        .items_center()
        .child(el().grow(1.))
        .child(label_text(signal.label()))
        .child(
            el().pin(
                None,
                Some((CONTROL_HEIGHT - PORT) / 2.),
                Some(-NODE_PAD - PORT / 2.),
                None,
            )
            .child(port),
        )
}

pub(crate) fn label_text(label: &str) -> El {
    words(label, LABEL, fonts::REGULAR, ladder::foreground_alpha(0.78)).truncate()
}

fn small_button(
    icon: IconName,
    key: String,
    label: String,
    act: impl Fn(&mut Luma, &mut Tx) + 'static,
) -> El {
    icon_button(icon, Enabled::Yes)
        .key(key)
        .on_press_tx(act)
        .el()
        .agent_node(Role::Button, label)
}

/// A press on a card's body selects it, and a drag moves it with the rest
/// of the selection.
fn card_drag(host: &HostRef, id: &str) -> impl Fn(&mut Luma, &mut rune::Drag, &mut Tx) + 'static {
    let (host, id) = (host.clone(), id.to_owned());
    move |s: &mut Luma, drag: &mut rune::Drag, tx: &mut Tx| {
        let [x, y] = drag.window_point();
        let at = Pt::new(x, y);
        match drag.phase {
            Phase::Down => {
                canvas::card_press(&host, s, &id, at, drag.press_mods().shift);
                if !tx.text_focused() {
                    tx.focus(CANVAS_KEY, false);
                }
            }
            Phase::Move => moved_only(canvas::drag_move(&host, s, at), tx),
            Phase::Up if drag.cancelled() => cancel(&host, s),
            Phase::Up => canvas::release(&host, s, at, tx),
        }
    }
}

/// Each card reports its size for the cards placed around it. It is laid
/// out at actual size, so its size is in canvas points.
fn measure(host: &HostRef, id: &str) -> impl Fn(&mut Luma, [f32; 4], &mut Tx) + 'static {
    let (host, id) = (host.clone(), id.to_owned());
    move |s: &mut Luma, [_, _, w, h]: [f32; 4], tx: &mut Tx| {
        let size = [w, h];
        let changed = canvas::canvas_of(&host, s).is_some_and(|canvas| {
            let sizes = &mut canvas.geometry.sizes;
            let changed = sizes
                .get(&id)
                .is_none_or(|was| (was[0] - size[0]).abs() > 0.5 || (was[1] - size[1]).abs() > 0.5);
            if changed {
                sizes.insert(id.clone(), size);
            }
            changed
        });
        if !changed {
            tx.live_only();
        }
    }
}

fn node_card(cx: &Ctx, id: &str) -> El {
    let node = &cx.graph.nodes[id];
    let state = &cx.sheet.canvas;
    let label = edit::label(cx.graph, id);
    let mut rows = Vec::new();
    let mark = if node.kind.is_output() {
        ladder::foreground()
    } else {
        let from = Source::Node(id.to_owned());
        let signal = source_signal(cx.graph, &state.drafts, &from);
        rows.push(output_row(output_port(cx, from, &label), signal));
        ladder::signal(signal)
    };
    rows.extend(
        state
            .rename_error
            .as_ref()
            .filter(|(at, _)| at == id)
            .map(|(_, error)| luma_ui::notice::line(error.clone())),
    );
    rows.extend(body(cx, id));
    rows.extend(
        cx.controls
            .random
            .get(id)
            .map(|preview| random_preview(cx, preview)),
    );
    let head = header(
        mark,
        title(cx, id, &label),
        add::family(node.kind),
        title_buttons(cx, id),
    );
    let menu = cx.host.clone();
    let at = id.to_owned();
    plate(
        canvas::card_width(state, cx.graph, id),
        state.selected.contains(id),
        head,
        rows,
    )
    .key(format!("arrange-sheet/node/{id}"))
    .on_drag(card_drag(cx.host, id))
    .on_layout_tx(measure(cx.host, id))
    .on_secondary_press(
        move |s: &mut Luma, press: rune::PointerPress, _tx: &mut Tx| {
            let place = (at.clone(), Pt::new(press.x, press.y));
            with_sheet(&menu, s, |sheet| {
                sheet.canvas.adding = None;
                sheet.canvas.port_menu = None;
                sheet.canvas.card_menu = Some(place);
            });
        },
    )
    .agent_node(Role::Card, label)
}

fn title(cx: &Ctx, id: &str, label: &str) -> El {
    let rename = cx.sheet.canvas.rename.as_ref();
    if let Some(rename) = rename.filter(|rename| rename.id == id && rename.setting.is_none()) {
        return rename_field(cx, rename, format!("Rename {label}"));
    }
    let (host, at) = (cx.host.clone(), id.to_owned());
    // The title drags the card as its body does, and a double click on it
    // renames the node.
    title_text(label)
        .key(format!("arrange-sheet/title/{id}"))
        .on_drag(card_drag(cx.host, id))
        .on_double_press_tx(move |s: &mut Luma, tx: &mut Tx| {
            canvas::rename_start(&host, s, &at, None, tx);
        })
        .agent_node(Role::Text, label.to_owned())
}

fn rename_field(cx: &Ctx, rename: &canvas::Rename, label: String) -> El {
    let (lens, events) = (cx.host.clone(), cx.host.clone());
    let field = cx
        .sheet
        .canvas
        .rename_field
        .view(move |s: &mut Luma| &mut sheet_of(&lens, s).canvas.rename_field)
        .key(canvas::rename_key(&rename.id, rename.setting.as_deref()))
        .draft(true)
        .on_event(
            move |s: &mut Luma, event: FieldEvent, tx: &mut Tx| match event {
                FieldEvent::Submitted => canvas::rename_finish(&events, s, true, true, tx),
                FieldEvent::Cancelled => canvas::rename_finish(&events, s, false, true, tx),
                // A press elsewhere: focus goes where the press sends it.
                FieldEvent::Blurred => canvas::rename_finish(&events, s, true, false, tx),
                _ => {}
            },
        )
        .build();
    luma_ui::field()
        .w_full()
        .child(field)
        .agent_node(Role::Input, label)
}

/// A value shows only its name: its field comes with the type of the first
/// input it is wired into.
fn draft_card(cx: &Ctx, index: usize, draft: &Draft) -> El {
    let label = format!("New {}", draft.kind.label().to_lowercase());
    let host = cx.host.clone();
    let discard = small_button(
        IconName::Close,
        format!("arrange-sheet/discard-draft/{index}"),
        format!("Discard {label}"),
        move |s, _tx| {
            with_sheet(&host, s, |sheet| {
                let drafts = &mut sheet.canvas.drafts;
                if index < drafts.len() {
                    drafts.remove(index);
                }
            });
        },
    );
    let from = Source::Draft(index);
    let signal = source_signal(cx.graph, &cx.sheet.canvas.drafts, &from);
    let mut rows = vec![output_row(output_port(cx, from, &label), signal)];
    if draft.kind != Kind::Value {
        rows.push(luma_ui::caption("Drag its output onto an input"));
    }
    let head = header(
        ladder::signal(signal),
        title_text(&label),
        add::family(draft.kind),
        vec![discard],
    );
    let host = cx.host.clone();
    plate(canvas::NODE_W, false, head, rows)
        .key(format!("arrange-sheet/draft/{index}"))
        .on_drag(move |s: &mut Luma, drag: &mut rune::Drag, tx: &mut Tx| {
            let [x, y] = drag.window_point();
            let at = Pt::new(x, y);
            match drag.phase {
                Phase::Down => {
                    canvas::draft_press(&host, s, index, at);
                    tx.focus(CANVAS_KEY, false);
                }
                Phase::Move => moved_only(canvas::drag_move(&host, s, at), tx),
                Phase::Up if drag.cancelled() => cancel(&host, s),
                Phase::Up => canvas::release(&host, s, at, tx),
            }
        })
        .agent_node(Role::Card, label)
}

/// Bottom left: adding a node, and the zoom.
fn toolbar(cx: &Ctx) -> El {
    let lens = &cx.sheet.canvas.lens;
    let add = cx.host.clone();
    // Built again only once the camera rests; the button reads the zoom as
    // it moves.
    let percent = canvas::percent(lens.zoom.get());
    let mut bar = row()
        .items_center()
        .padding(4.)
        .gap(2.)
        .child(
            luma_ui::button("Add node", Enabled::Yes)
                .key("arrange-sheet/graph-add-node")
                .on_press_tx(move |s: &mut Luma, _tx: &mut Tx| {
                    let at = canvas::canvas_of(&add, s).map(|canvas| canvas.centre());
                    if let Some(at) = at {
                        add::open(&add, s, at);
                    }
                })
                .el()
                .agent_node(Role::Button, "Add node"),
        )
        .child(el().mx(4.).w(1.).h(14.).fill(glass::hairline(0.10)))
        .child(
            el().size(0., 0.)
                .agent_node(Role::Text, format!("Zoom {percent}")),
        );
    for (icon, words_, name, key) in [
        (Some(IconName::Minus), "", "Zoom out", "-"),
        (None, "", "Actual size", "0"),
        (Some(IconName::Plus), "", "Zoom in", "+"),
        (None, "Fit", "Fit graph", "fit"),
    ] {
        let host = cx.host.clone();
        let control = match (icon, key) {
            (Some(icon), _) => icon_button(icon, Enabled::Yes),
            // Wide enough for any zoom, as the words change unlaid out.
            (None, "0") => luma_ui::button("", Enabled::Yes).map(|button| {
                button.child(
                    luma_ui::chip::chip_label(&percent)
                        .w(40.)
                        .align(rune::Align::Center)
                        .live_text(&lens.percent),
                )
            }),
            (None, _) => luma_ui::button(words_, Enabled::Yes),
        };
        bar = bar.child(
            control
                .key(format!("arrange-sheet/graph-{key}"))
                .on_press_tx(move |s: &mut Luma, tx: &mut Tx| {
                    canvas::key(&host, s, key, tx);
                })
                .el()
                .agent_node(Role::Button, name),
        );
    }
    el().pin(Some(TOOLBAR_INSET), None, None, Some(TOOLBAR_INSET))
        .child(float::frosted_card(bar))
}

/// The key to the wires' colours.
fn legend() -> El {
    let line = Signal::ALL.iter().fold(
        row().items_center().gap(12.).px(10.).py(7.),
        |line, signal| {
            line.child(
                row()
                    .items_center()
                    .gap(5.)
                    .child(
                        el().size(DOT, DOT)
                            .radius(DOT / 2.)
                            .fill(ladder::signal(*signal)),
                    )
                    .child(
                        words(
                            signal.label(),
                            12.,
                            fonts::REGULAR,
                            ladder::muted_foreground(),
                        )
                        .agent_node(Role::Text, signal.label()),
                    ),
            )
        },
    );
    el().pin(None, None, Some(TOOLBAR_INSET), Some(TOOLBAR_INSET))
        .child(float::frosted_card(line))
        .agent_node(Role::Card, "Wire colours")
}

/// Dots on the ground, with a faint line through every fifth, that pan and
/// zoom with the cards, so a move reads as the view moving. It paints again
/// as the camera moves, without a build.
fn grid(lens: &canvas::Lens) -> El {
    let (dot, line) = (glass::hairline(0.16), glass::hairline(0.035));
    let camera = lens.clone();
    canvas_with_live(&lens.grid, move |[w, h], _, mut shape| {
        let canvas::Camera { offset, zoom } = camera.camera();
        let mut step = GRID * zoom;
        let mut every = MAJOR;
        while step < GRID_MIN {
            step *= 2.;
            // The lines stay where they were while the dots between thin out.
            every = (every / 2).max(1);
        }
        let size = (1.6 * zoom).clamp(1., 2.);
        let first = |origin: f32| (-origin / step).ceil() as i64;
        let (cols, rows) = (first(offset.x), first(offset.y));
        let major = every as i64;
        let mut i = cols;
        loop {
            let x = offset.x + i as f32 * step;
            if x > w {
                break;
            }
            if i.rem_euclid(major) == 0 {
                shape = shape.rect([x.round(), 0., 1., h], line);
            }
            i += 1;
        }
        let mut j = rows;
        loop {
            let y = offset.y + j as f32 * step;
            if y > h {
                break;
            }
            if j.rem_euclid(major) == 0 {
                shape = shape.rect([0., y.round(), w, 1.], line);
            }
            let mut i = cols;
            loop {
                let x = offset.x + i as f32 * step;
                if x > w {
                    break;
                }
                shape = shape.rect([x - size / 2., y - size / 2., size, size], dot);
                i += 1;
            }
            j += 1;
        }
        shape
    })
    .absolute(0., 0.)
    .w_full()
    .h_full()
}

/// The box a drag on the bare canvas draws.
fn marquee(cx: &Ctx) -> Option<El> {
    let Some(Gesture::Marquee { from, to, .. }) = &cx.sheet.canvas.gesture else {
        return None;
    };
    let [ox, oy, _, _] = cx.sheet.canvas.geometry.canvas;
    let (left, top) = (from.x.min(to.x) - ox, from.y.min(to.y) - oy);
    let (w, h) = ((to.x - from.x).abs(), (to.y - from.y).abs());
    Some(
        el().absolute(left, top)
            .size(w, h)
            .radius(2.)
            .fill(alpha(ladder::primary(), 0.08))
            .border_all(1., alpha(ladder::primary(), 0.6)),
    )
}

fn card_menu(cx: &Ctx) -> Option<El> {
    let (id, at) = cx.sheet.canvas.card_menu.clone()?;
    let node = cx.graph.nodes.get(&id)?;
    let close = |host: &HostRef, s: &mut Luma| {
        with_sheet(host, s, |sheet| sheet.canvas.card_menu = None);
    };
    let (host, at_id) = (cx.host.clone(), id.clone());
    let mut menu = luma_ui::menu::ContextMenu::new("arrange-sheet/graph-card-menu", (at.x, at.y))
        .item("Rename", move |s: &mut Luma, tx: &mut Tx| {
            close(&host, s);
            canvas::rename_start(&host, s, &at_id, None, tx);
        });
    if !node.kind.is_output() {
        let host = cx.host.clone();
        menu = menu.destructive("Delete", move |s: &mut Luma, tx: &mut Tx| {
            close(&host, s);
            canvas::delete_node(&host, s, &id, tx);
        });
    }
    let host = cx.host.clone();
    Some(menu.render(move |s: &mut Luma, _tx: &mut Tx| close(&host, s)))
}

/// What can feed an input: a value, the sources it can grow, then the
/// nodes already on the canvas.
fn port_menu(cx: &Ctx) -> Option<El> {
    let ((id, input), at) = cx.sheet.canvas.port_menu.clone()?;
    cx.graph.nodes.get(&id)?;
    let close = |host: &HostRef, s: &mut Luma| {
        with_sheet(host, s, |sheet| sheet.canvas.port_menu = None);
    };
    let mut menu = luma_ui::menu::ContextMenu::new("arrange-sheet/graph-port-menu", (at.x, at.y));
    if let Some(chip) = chip(cx.graph, &id, &input) {
        for (label, pick) in chip.options {
            let (host, at, name) = (cx.host.clone(), id.clone(), input.clone());
            menu = menu.item(label, move |s: &mut Luma, tx: &mut Tx| {
                close(&host, s);
                canvas::pick(&host, s, &at, &name, pick.clone(), tx);
            });
        }
    }
    let targets = edit::link_candidates(cx.graph, &id, &input);
    if !targets.is_empty() {
        menu = menu.separator();
    }
    for target in targets {
        let (host, at, name) = (cx.host.clone(), id.clone(), input.clone());
        menu = menu.item(
            describe(cx.graph, &target),
            move |s: &mut Luma, tx: &mut Tx| {
                close(&host, s);
                canvas::link(&host, s, &at, &name, &target, tx);
            },
        );
    }
    let host = cx.host.clone();
    Some(menu.render(move |s: &mut Luma, _tx: &mut Tx| close(&host, s)))
}

struct Link {
    from: Source,
    to: Port,
    color: Color,
    gradient: Option<(Color, Color)>,
    /// What the agent reads it as: "Time 1 → Curve 1 x".
    name: String,
}

fn gradient_ends(graph: &ClipGraph, id: &str) -> Option<(Color, Color)> {
    let Some(Input::Gradient(gradient)) = graph.nodes.get(id)?.inputs.get("gradient") else {
        return None;
    };
    let display = |stop: &p::ColorStop| luma_ui::arg::gradient::Light::opaque(stop.color).display();
    Some((
        display(gradient.stops.first()?),
        display(gradient.stops.last()?),
    ))
}

/// One wire as painted.
struct Stroke {
    from: Pt,
    to: Pt,
    /// Whether a move carries its start, its end.
    carried: [bool; 2],
    width: f32,
    color: Color,
    gradient: Option<(Color, Color)>,
}

impl Stroke {
    /// Its curve with its carried ends `by` away, from `corner`.
    fn points(&self, by: Pt, corner: Pt) -> Vec<[f32; 2]> {
        let end = |at: Pt, carried: bool| if carried { at.plus(by) } else { at };
        wire_path(
            end(self.from, self.carried[0]),
            end(self.to, self.carried[1]),
        )
        .into_iter()
        .map(|at| [at.x - corner.x, at.y - corner.y])
        .collect()
    }
}

/// In sRGB: red to magenta through
/// linear light reads magenta most of the way.
fn mix(a: Color, b: Color, t: f32) -> Color {
    use luma_patterns::color_space::{srgb_decode, srgb_encode};
    let channel = |a: f32, b: f32| {
        let (a, b) = (srgb_encode(f64::from(a)), srgb_encode(f64::from(b)));
        srgb_decode(a + (b - a) * f64::from(t)) as f32
    };
    Color {
        r: channel(a.r, b.r),
        g: channel(a.g, b.g),
        b: channel(a.b, b.b),
        a: a.a + (b.a - a.a) * t,
    }
}

fn wires(cx: &Ctx, ends: &canvas::Ends) -> El {
    let state = &cx.sheet.canvas;
    let graph = cx.graph;
    let detach = state.dragging().and_then(|(_, detach)| detach.cloned());
    let links: Vec<Link> = links(graph)
        .into_iter()
        .map(|(from, (id, input))| {
            let signal = canvas::input_signal(graph, &id, &input).unwrap_or(Signal::Number);
            Link {
                gradient: (signal == Signal::Color)
                    .then(|| gradient_ends(graph, &from))
                    .flatten(),
                name: format!(
                    "{} → {} {}",
                    edit::label(graph, &from),
                    edit::label(graph, &id),
                    port_name(&input)
                ),
                from: Source::Node(from),
                to: (id, input),
                color: ladder::signal(signal),
            }
        })
        .filter(|link| detach.as_ref() != Some(&link.to))
        .collect();
    let dragged = match &state.gesture {
        Some(Gesture::Wire { from, at, snap, .. }) => Some((
            from.clone(),
            *at,
            snap.clone(),
            ladder::signal(source_signal(graph, &state.drafts, from)),
        )),
        _ => None,
    };
    let (hover, picked) = (state.hover.as_ref(), state.wire.as_ref());
    let mut names = Vec::new();
    let mut strokes = Vec::new();
    for link in &links {
        let (Some(from), Some(to)) = (ends.output(&link.from), ends.input(&link.to)) else {
            continue;
        };
        let lit = hover == Some(&link.to) || picked == Some(&link.to);
        // Opaque, or the steps of the curve would darken where they overlap.
        let color = if lit {
            lighten(link.color, 0.15)
        } else {
            link.color
        };
        strokes.push(Stroke {
            from,
            to,
            carried: [
                state.carries(&link.from),
                state.carries(&Source::Node(link.to.0.clone())),
            ],
            width: if lit { WIRE_WIDTH + 1.5 } else { WIRE_WIDTH },
            color,
            gradient: link.gradient,
        });
        names.push((
            Pt::new((from.x + to.x) / 2., (from.y + to.y) / 2.),
            link.name.clone(),
        ));
    }
    if let Some((from, at, snap, color)) = &dragged {
        let to = snap
            .as_ref()
            .and_then(|to| ends.input(to))
            .unwrap_or_else(|| state.world(*at));
        if let Some(from) = ends.output(from) {
            strokes.push(Stroke {
                from,
                to,
                carried: [false; 2],
                width: WIRE_WIDTH + 1.,
                color: *color,
                gradient: None,
            });
        }
    }
    // Painted on a layer just large enough for every wire and its casing
    // and, while a move runs, for the canvas in view, where it may carry
    // them.
    const CASING: f32 = 1.;
    let room = WIRE_WIDTH + 1.5 + CASING;
    let mut reach: Vec<Pt> = strokes
        .iter()
        .flat_map(|stroke| stroke.points(Pt::default(), Pt::default()))
        .map(|[x, y]| Pt::new(x, y))
        .collect();
    if matches!(
        state.gesture,
        Some(Gesture::Move { .. } | Gesture::MoveDraft { .. })
    ) {
        let [x, y, w, h] = state.geometry.canvas;
        reach.extend([
            state.world(Pt::new(x, y)),
            state.world(Pt::new(x + w, y + h)),
        ]);
    }
    let [left, top, right, bottom] = reach.iter().fold(
        [f32::MAX, f32::MAX, f32::MIN, f32::MIN],
        |[l, t, r, b], at| [l.min(at.x), t.min(at.y), r.max(at.x), b.max(at.y)],
    );
    let mut layer = el().absolute(0., 0.).size(0., 0.);
    if !strokes.is_empty() {
        let corner = Pt::new(left - room, top - room);
        // Each wire runs over a dark casing, so it reads where it crosses a
        // card's edge or another wire.
        let casing = glass::scrim(0.55);
        let carried = state.lens.carried.clone();
        let paint = canvas_with_live(&state.lens.wires, move |_, _, shape| {
            let [x, y] = carried.get();
            let paths: Vec<_> = strokes
                .iter()
                .map(|stroke| stroke.points(Pt::new(x, y), corner))
                .collect();
            let cased = strokes
                .iter()
                .zip(&paths)
                .fold(shape, |shape, (stroke, points)| {
                    shape.stroke(points.clone(), stroke.width + 2. * CASING, casing)
                });
            strokes
                .iter()
                .zip(paths)
                .fold(cased, |shape, (stroke, points)| match stroke.gradient {
                    None => shape.stroke(points, stroke.width, stroke.color),
                    Some((a, b)) => {
                        let (x0, x1) = (points[0][0], points[points.len() - 1][0]);
                        points.windows(2).fold(shape, |shape, pair| {
                            let t = if x1 == x0 {
                                0.
                            } else {
                                ((pair[0][0] + pair[1][0]) / 2. - x0) / (x1 - x0)
                            };
                            shape.stroke(pair.to_vec(), stroke.width, mix(a, b, t.clamp(0., 1.)))
                        })
                    }
                })
        })
        .absolute(corner.x, corner.y)
        .size(right + room - corner.x, bottom + room - corner.y);
        layer = layer.child(paint);
    }
    names.into_iter().fold(layer, |layer, (mid, name)| {
        layer.child(
            el().absolute(mid.x - 2., mid.y - 2.)
                .size(4., 4.)
                .agent_node(Role::Text, name),
        )
    })
}

fn title_buttons(cx: &Ctx, id: &str) -> Vec<El> {
    let node = &cx.graph.nodes[id];
    if node.kind != Kind::Curve || !canvas::curve_open(&cx.sheet.canvas, cx.graph, id) {
        return Vec::new();
    }
    let label = edit::label(cx.graph, id);
    let wide = cx.sheet.canvas.wide.contains(id);
    let (host, at) = (cx.host.clone(), id.to_owned());
    let widen = small_button(
        if wide {
            IconName::Minimize
        } else {
            IconName::Expand
        },
        format!("arrange-sheet/widen/{id}"),
        format!("{} {label}", if wide { "Narrow" } else { "Widen" }),
        move |s, _tx| {
            with_sheet(&host, s, |sheet| {
                let wide = &mut sheet.canvas.wide;
                if !wide.remove(&at) {
                    wide.insert(at.clone());
                }
            });
        },
    );
    let close = small_button(
        IconName::ChevronUp,
        format!("arrange-sheet/collapse/{id}"),
        format!("Collapse {label}"),
        toggle_curve(cx.host, id, true),
    );
    vec![widen, close]
}

fn toggle_curve(host: &HostRef, id: &str, open: bool) -> impl Fn(&mut Luma, &mut Tx) + 'static {
    let (host, at) = (host.clone(), id.to_owned());
    move |s: &mut Luma, _tx: &mut Tx| {
        with_sheet(&host, s, |sheet| {
            sheet.canvas.expanded.insert(at.clone(), !open);
        });
    }
}

fn body(cx: &Ctx, id: &str) -> Vec<El> {
    let node = &cx.graph.nodes[id];
    let rows = |cx: &Ctx| -> Vec<El> {
        definition(node.kind)
            .inputs
            .iter()
            .filter(|(input, _)| visible(node, input))
            .map(|(input, _)| input_row(cx, id, input))
            .collect()
    };
    match node.kind {
        Kind::Curve => curve_rows(cx, id),
        Kind::Math => std::iter::once(op_select(cx, id, node))
            .chain(list_rows(cx, id, "values"))
            .collect(),
        Kind::Laser => std::iter::once(laser_preview(cx))
            .chain(settings(cx, id, node))
            .chain(rows(cx))
            .collect(),
        Kind::Value => cx
            .controls
            .fields
            .get(&(id.to_owned(), "value".to_owned()))
            .map(|field| {
                el().w_full()
                    .child(field_element(cx, id, "value", "Value", field))
                    .agent_node(Role::Row, "Value")
            })
            .into_iter()
            .collect(),
        _ => settings(cx, id, node).into_iter().chain(rows(cx)).collect(),
    }
}

fn text_setting(cx: &Ctx, id: &str, name: &str, current: &str) -> El {
    let typing = cx
        .sheet
        .canvas
        .rename
        .as_ref()
        .filter(|rename| rename.id == id && rename.setting.as_deref() == Some(name));
    let label = sentence_case(name);
    let control = match typing {
        Some(rename) => rename_field(cx, rename, label.clone()),
        None => {
            let (host, at, setting) = (cx.host.clone(), id.to_owned(), name.to_owned());
            float::segmented().w_full().child(
                float::segment(
                    current.to_owned(),
                    true,
                    format!("arrange-sheet/setting/{id}/{name}/chip"),
                )
                .on_press_tx(move |s: &mut Luma, tx: &mut Tx| {
                    canvas::rename_start(&host, s, &at, Some(&setting), tx);
                })
                .agent_node(Role::Button, format!("{label}: {current}")),
            )
        }
    };
    if name == "name" {
        return control;
    }
    row()
        .w_full()
        .h(CONTROL_HEIGHT)
        .items_center()
        .gap(8.)
        .child(label_text(&label))
        .child(el().grow(1.).min_w(0.).max_w(140.).child(control))
}

/// A curve's kind follows what it feeds, and a math node's op is its own
/// row.
fn settings(cx: &Ctx, id: &str, node: &Node) -> Option<El> {
    let defs = &definition(node.kind).settings;
    let shown: Vec<_> = defs
        .iter()
        .filter(|(name, _)| !matches!(node.kind, Kind::Curve | Kind::Math) && *name != "wrap")
        .collect();
    if shown.is_empty() {
        return None;
    }
    let mut column = col().w_full().gap(ROW_GAP);
    for (name, setting) in shown {
        let current = node.setting(name).unwrap_or(setting.default);
        if setting.options.is_empty() {
            column = column.child(text_setting(cx, id, name, current));
            continue;
        }
        let mut track = float::segmented().w_full();
        for option in setting.options {
            let host = cx.host.clone();
            let (at, name, value) = (id.to_owned(), (*name).to_owned(), (*option).to_owned());
            track = track.child(
                float::segment(
                    sentence_case(option),
                    *option == current,
                    format!("arrange-sheet/{id}-{name}-{option}"),
                )
                .on_press_tx(move |s: &mut Luma, tx: &mut Tx| {
                    let (at, name, value) = (at.clone(), name.clone(), value.clone());
                    graph_live(&host, s, tx, move |graph| {
                        edit::set_setting(graph, &at, &name, &value)
                    });
                })
                .agent_node(Role::Button, sentence_case(option)),
            );
        }
        column = column.child(track);
    }
    if node.kind == Kind::Space {
        let on = node.setting("wrap") == Some("yes");
        let (host, at) = (cx.host.clone(), id.to_owned());
        column = column.child(
            row()
                .key(format!("arrange-sheet/{id}-wrap"))
                .w_full()
                .h(CONTROL_HEIGHT)
                .items_center()
                .cursor(rune::Cursor::Pointer)
                .child(label_text("Wrap"))
                .child(el().grow(1.))
                .child(float::switch(if on { 1. } else { 0. }))
                .on_press_tx(move |s: &mut Luma, tx: &mut Tx| {
                    let at = at.clone();
                    graph_live(&host, s, tx, move |graph| {
                        let value = if on { "no" } else { "yes" };
                        edit::set_setting(graph, &at, "wrap", value)
                    });
                })
                .agent_node(Role::Button, if on { "Wrap on" } else { "Wrap off" }),
        );
    }
    Some(column)
}

/// Live 2D preview for a `laser` output card: the current frame's projected
/// `(x, y)` points in `[-1, 1]²` in their beam colors.
fn laser_preview(cx: &Ctx) -> El {
    let points = laser_points(cx);
    let draw = cx
        .graph
        .laser()
        .map_or(p::laser::Draw::Beams, |laser| laser.draw);
    let plot = canvas_with(move |[w, h], _| {
        let pad = 10.;
        let inner_w = (w - 2. * pad).max(1.);
        let inner_h = (h - 2. * pad).max(1.);
        let to_px = |x: f64, y: f64| -> [f32; 2] {
            let u = ((x as f32) + 1.) * 0.5;
            let v = (1. - (y as f32)) * 0.5;
            [pad + u * inner_w, pad + v * inner_h]
        };
        let guide = glass::hairline(0.12);
        let mut shape = Shape::new()
            .stroke(vec![to_px(-1., 0.), to_px(1., 0.)], 1., guide)
            .stroke(vec![to_px(0., -1.), to_px(0., 1.)], 1., guide);
        if points.is_empty() {
            return shape;
        }
        let color_of = |a: f64, rgb: [f64; 3]| -> Color {
            let scaled = rgb.map(|c| (c * a).clamp(0., 1.));
            let max_c = scaled[0].max(scaled[1]).max(scaled[2]);
            Color {
                a: (max_c as f32).clamp(0.15, 1.0),
                ..luma_ui::arg::gradient::Light::opaque(scaled).display()
            }
        };
        let ghost = glass::hairline(0.22);
        if matches!(draw, p::laser::Draw::Line | p::laser::Draw::Loop) && points.len() >= 2 {
            let segs = if draw == p::laser::Draw::Loop {
                points.len()
            } else {
                points.len() - 1
            };
            for i in 0..segs {
                let (a0, p0) = points[i];
                let (a1, p1) = points[(i + 1) % points.len()];
                let lit =
                    p0.rgb.iter().any(|&c| c * a0 > 1e-4) || p1.rgb.iter().any(|&c| c * a1 > 1e-4);
                let mid: [f64; 3] =
                    std::array::from_fn(|c| 0.5 * (p0.rgb[c] * a0 + p1.rgb[c] * a1));
                shape = shape.stroke(
                    vec![to_px(p0.at[0], p0.at[1]), to_px(p1.at[0], p1.at[1])],
                    if lit { 1.75 } else { 1.0 },
                    if lit { color_of(1.0, mid) } else { ghost },
                );
            }
        }
        let r = if draw == p::laser::Draw::Beams {
            3.5
        } else {
            2.0
        };
        for &(a, pt) in &points {
            let lit = pt.rgb.iter().any(|&c| c * a > 1e-4);
            let [x, y] = to_px(pt.at[0], pt.at[1]);
            let dr = if lit { r } else { 2.0 };
            shape = shape.rounded_rect(
                [x - dr, y - dr, dr * 2., dr * 2.],
                dr,
                if lit { color_of(a, pt.rgb) } else { ghost },
            );
        }
        shape
    })
    .w_full()
    .h_full();
    el().w_full()
        .h(112.)
        .radius(8.)
        .clip_rounded(8.)
        .fill(glass::scrim(0.45))
        .border_all(1., glass::hairline(0.14))
        .child(plot)
}

fn laser_points(cx: &Ctx) -> Vec<(f64, p::laser::Point)> {
    let Some(subject) = cx.host.subject(cx.s) else {
        return Vec::new();
    };
    let Some(laser) = subject.graph.laser() else {
        return Vec::new();
    };
    let (beat, start, length) = match cx.host.beats(cx.s) {
        Some(b) => {
            let len = b.length.max(0.01);
            let at = if b.elapsed >= 0. && b.elapsed < len {
                b.start + b.elapsed
            } else {
                b.start + len * 0.5
            };
            (at, b.start, len)
        }
        None => (0., 0., 4.),
    };
    let cells: Vec<p::Cell> = (0..laser.count)
        .map(|i| p::Cell {
            id: format!("p:{i}"),
            group: "lasers".into(),
            world: [0., 0., 0.],
            uvz: [0., 0., 0.],
            home: [0., 0., -1.],
        })
        .collect();
    let Ok(prepared) = p::PreparedGraph::new(
        &p::standard_library(),
        subject.graph,
        p::Frame {
            cells: &cells,
            features: None,
            beat,
            clip_start: start,
            clip_duration: length,
            seed: subject.seed,
        },
    ) else {
        return Vec::new();
    };
    let Ok(values) = prepared.evaluate_batch(&[beat]) else {
        return Vec::new();
    };
    let Some(value) = values.get(p::laser::OUTPUT) else {
        return Vec::new();
    };
    let ids: Vec<String> = cells.iter().map(|c| c.id.clone()).collect();
    let Ok(mut frames) = p::laser::Layer::read(value, &ids, 1) else {
        return Vec::new();
    };
    frames.pop().unwrap_or_default()
}

fn random_preview(cx: &Ctx, preview: &luma_ui::arg::random::RandomPreview) -> El {
    let transport = cx
        .host
        .beats(cx.s)
        .zip(cx.host.subject(cx.s))
        .map(|(beats, subject)| luma_ui::arg::random::Transport {
            seed: subject.seed,
            beat: if (0. ..=beats.length).contains(&beats.elapsed) {
                beats.elapsed
            } else {
                0.
            },
            playing: beats.playing,
        })
        .unwrap_or_default();
    preview.view(transport)
}

fn curve_rows(cx: &Ctx, id: &str) -> Vec<El> {
    let node = &cx.graph.nodes[id];
    let label = edit::label(cx.graph, id);
    let inputs: Vec<&str> = definition(node.kind)
        .inputs
        .iter()
        .map(|(input, _)| *input)
        .filter(|input| visible(node, input))
        .collect();
    if canvas::curve_open(&cx.sheet.canvas, cx.graph, id) {
        let all = cx.sheet.canvas.defaults.contains(id);
        let unset =
            |input: &str| matches!(input, "low" | "high") && !node.inputs.contains_key(input);
        let mut rows: Vec<El> = inputs
            .iter()
            .filter(|input| all || !unset(input))
            .map(|input| input_row(cx, id, input))
            .collect();
        if !all && inputs.iter().any(|input| unset(input)) {
            let (host, at) = (cx.host.clone(), id.to_owned());
            rows.push(
                row().w_full().child(
                    luma_ui::button("Low and high", Enabled::Yes)
                        .key(format!("arrange-sheet/defaults/{id}"))
                        .on_press_tx(move |s: &mut Luma, _tx: &mut Tx| {
                            with_sheet(&host, s, |sheet| {
                                sheet.canvas.defaults.insert(at.clone());
                            });
                        })
                        .el()
                        .agent_node(Role::Button, format!("More {label} inputs")),
                ),
            );
        }
        return rows;
    }
    let picture = el()
        .key(format!("arrange-sheet/plot/{id}"))
        .w_full()
        .cursor(rune::Cursor::Pointer)
        .child(strip::plot(&curve_value(cx.graph, id), PLOT_H))
        .on_press_tx(toggle_curve(cx.host, id, false))
        .agent_node(Role::Button, format!("Expand {label}"));
    let summary = curve_summary(cx.graph, id);
    let mut line = el().w_full().child(
        row().w_full().h(CONTROL_HEIGHT).items_center().child(
            words(
                summary.clone(),
                LABEL,
                fonts::REGULAR,
                ladder::muted_foreground(),
            )
            .truncate()
            .agent_node(Role::Text, summary),
        ),
    );
    if let Some(port) = input_port(cx, id, "x") {
        line = line.child(port_slot(port));
    }
    let wired = inputs
        .into_iter()
        .filter(|input| *input != "x")
        .filter(|input| node.inputs.get(*input).and_then(Input::source).is_some())
        .map(|input| input_row(cx, id, input));
    [picture, line].into_iter().chain(wired).collect()
}

/// A math node's op, across the card under its output. A subtraction takes
/// exactly two items, so it is offered only then.
fn op_select(cx: &Ctx, id: &str, node: &Node) -> El {
    let count = match node.inputs.get("values") {
        Some(Input::List(items)) => items.len(),
        _ => 0,
    };
    let current = node.setting("op").unwrap_or("*");
    let ops: Vec<&'static str> = definition(Kind::Math)
        .setting("op")
        .map_or(&[][..], |setting| setting.options)
        .iter()
        .copied()
        .filter(|op| *op != "-" || count == 2 || current == "-")
        .collect();
    let names: Vec<&str> = ops.iter().map(|op| op_symbol(op)).collect();
    let key = menu_key(id, "op");
    let (toggle, choose) = (cx.host.clone(), cx.host.clone());
    let at = id.to_owned();
    luma_ui::arg::select::luma_arg_select(
        format!("arrange-sheet/{id}.op"),
        op_symbol(current),
        &names,
        menu_visibility(cx.sheet, Menu::Source(key)),
        move |s: &mut Luma, _tx: &mut Tx| toggle_menu(&toggle, s, Menu::Source(key)),
        move |s: &mut Luma, index: usize, tx: &mut Tx| {
            let Some(op) = ops.get(index).copied() else {
                return;
            };
            let at = at.clone();
            with_sheet(&choose, s, |sheet| sheet.open = None);
            graph_live(&choose, s, tx, move |graph| {
                edit::set_setting(graph, &at, "op", op)
            });
        },
    )
    .w_full()
}

/// A, B, C…: what a math node's items are called on its card.
fn item_letter(index: usize) -> String {
    char::from_u32(u32::from(b'A') + index as u32)
        .filter(char::is_ascii_uppercase)
        .map_or_else(|| format!("{}", index + 1), String::from)
}

fn list_rows(cx: &Ctx, id: &str, input: &'static str) -> Vec<El> {
    let node = &cx.graph.nodes[id];
    let items: &[Input] = match node.inputs.get(input) {
        Some(Input::List(items)) => items,
        _ => &[],
    };
    let mut rows: Vec<El> = items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let key = item_key(input, index);
            let letter = item_letter(index);
            let control = match (
                item.source(),
                cx.controls.fields.get(&(id.to_owned(), key.clone())),
            ) {
                (Some(from), _) => {
                    let name = graph::from_name(cx.graph, from);
                    label_line(
                        &letter,
                        Some(
                            words(
                                name.clone(),
                                LABEL,
                                fonts::REGULAR,
                                ladder::muted_foreground(),
                            )
                            .truncate()
                            .agent_node(Role::Text, name),
                        ),
                    )
                }
                (None, Some(field)) => field_element(cx, id, &key, &letter, field),
                (None, None) => label_line(&letter, None),
            };
            let (host, at) = (cx.host.clone(), id.to_owned());
            let remove = small_button(
                IconName::Minus,
                format!("arrange-sheet/remove-item/{id}/{input}/{index}"),
                format!(
                    "Remove {} item {}",
                    field_name(cx.graph, id, input),
                    index + 1
                ),
                move |s, tx| {
                    let at = at.clone();
                    graph_live(&host, s, tx, move |graph| {
                        edit::remove_item(graph, &at, input, index)
                    });
                },
            );
            let mut line = row()
                .w_full()
                .min_h(CONTROL_HEIGHT)
                .items_center()
                .gap(4.)
                .child(el().grow(1.).min_w(0.).child(control))
                .child(remove);
            if let Some(port) = input_port(cx, id, &key) {
                line = line.child(port_slot(port));
            }
            line.agent_node(Role::Row, format!("Item {}", index + 1))
        })
        .collect();
    if node.setting("op") != Some("-") {
        let mut line = row().w_full().h(CONTROL_HEIGHT).items_center();
        if let Some(port) = input_port(cx, id, input) {
            line = line.child(port_slot(port));
        }
        rows.push(line.child(add_item_button(cx, id, input)));
    }
    rows
}

fn add_item_button(cx: &Ctx, id: &str, input: &str) -> El {
    let (host, at, name) = (cx.host.clone(), id.to_owned(), input.to_owned());
    small_button(
        IconName::Plus,
        format!("arrange-sheet/add-item/{id}/{input}"),
        format!("Add to {}", field_name(cx.graph, id, input)),
        move |s, tx| {
            let (at, name) = (at.clone(), name.clone());
            graph_live(&host, s, tx, move |graph| edit::add_item(graph, &at, &name));
        },
    )
}

/// A label at the left of a row's first line, and what it reads at the
/// right.
fn label_line(label: &str, reading: Option<El>) -> El {
    let line = row()
        .w_full()
        .h(CONTROL_HEIGHT)
        .items_center()
        .gap(8.)
        .child(el().grow(1.).min_w(0.).child(label_text(label)));
    match reading {
        Some(reading) => line.child(el().min_w(0.).max_w(150.).child(reading)),
        None => line,
    }
}

/// A row is a field that holds its own label when the input holds a value;
/// otherwise the label, and what feeds the input, which lists what else can.
fn input_row(cx: &Ctx, id: &str, input: &str) -> El {
    let node = &cx.graph.nodes[id];
    let label = input_label(input);
    let field = match node.inputs.get(input) {
        Some(Input::Wire(_) | Input::List(_)) => None,
        _ => cx.controls.fields.get(&(id.to_owned(), input.to_owned())),
    };
    let content = match field {
        Some(field) => field_element(cx, id, input, &label, field),
        None => {
            let reading = match chip(cx.graph, id, input) {
                Some(chip) => Some(source_button(cx, id, input, chip.reading)),
                None => {
                    let structural = matches!(
                        edit::spec(cx.graph, id, input).map(|spec| spec.ty),
                        Some(Ty::Points | Ty::Time | Ty::Button | Ty::Coordinate | Ty::Values)
                    );
                    (!structural).then(|| {
                        let note = edit::empty_note(node, input);
                        words(note, LABEL, fonts::REGULAR, ladder::muted_foreground())
                            .truncate()
                            .agent_node(Role::Text, note)
                    })
                }
            };
            label_line(&label, reading)
        }
    };
    let mut line = el().w_full().child(content);
    if let Some(port) = input_port(cx, id, input) {
        line = line.child(port_slot(port));
    }
    let (host, port) = (cx.host.clone(), (id.to_owned(), input.to_owned()));
    line.on_secondary_press(
        move |s: &mut Luma, press: rune::PointerPress, _tx: &mut Tx| {
            open_port_menu(&host, s, port.clone(), Pt::new(press.x, press.y));
        },
    )
    .agent_node(Role::Row, sentence_case(&label))
}

/// What feeds an input, as a select: a press lists what else can.
fn source_button(cx: &Ctx, id: &str, input: &str, reading: String) -> El {
    let key = format!("arrange-sheet/{id}.{input} source");
    let (host, port, read) = (
        cx.host.clone(),
        (id.to_owned(), input.to_owned()),
        key.clone(),
    );
    let ink = ladder::foreground_alpha(0.62);
    luma_ui::button("", Enabled::Yes)
        .map(|el| {
            el.key(key)
                .min_w(0.)
                .px(6.)
                .gap(4.)
                .child(words(reading.clone(), LABEL, fonts::REGULAR, ink).truncate())
                .child(IconName::ChevronDown.el(12.).color(ink))
        })
        .on_press_tx(move |_s: &mut Luma, tx: &mut Tx| {
            let (host, port) = (host.clone(), port.clone());
            tx.read_layout(
                read.clone(),
                move |s: &mut Luma, rect: Option<[f32; 4]>, _tx: &mut Tx| {
                    // Under the button as the camera draws it.
                    let at = canvas::canvas_of(&host, s)
                        .zip(rect)
                        .map(|(canvas, [x, y, _, h])| {
                            canvas.screen(canvas.laid_out(Pt::new(x, y + h + 2.)))
                        });
                    open_port_menu(&host, s, port.clone(), at.unwrap_or_default());
                },
            );
        })
        .el()
        .agent_node(Role::Select, reading)
}

fn number_commit(
    host: &HostRef,
    id: &str,
    input: &str,
    item: Option<usize>,
    scale: f64,
) -> impl Fn(&mut Luma, f64, &mut Tx) + 'static {
    let (host, at, input) = (host.clone(), id.to_owned(), input.to_owned());
    move |s: &mut Luma, value: f64, tx: &mut Tx| {
        let (at, input) = (at.clone(), input.clone());
        graph_live(&host, s, tx, move |graph| match item {
            Some(index) => edit::set_item(graph, &at, &input, index, Input::Number(value / scale)),
            None => edit::set_input(graph, &at, &input, Some(Input::Number(value / scale))),
        });
    }
}

pub(crate) fn number_editor<'a>(
    host: &HostRef,
    graph: &ClipGraph,
    id: &str,
    key: &str,
    number: &'a luma_ui::arg::number::DraftedNumber,
) -> luma_ui::arg::number::NumberField<'a, Luma, f64> {
    let input = key.split('#').next().unwrap_or(key).to_owned();
    let item = key
        .split_once('#')
        .and_then(|(_, index)| index.parse::<usize>().ok());
    let spec = edit::spec(graph, id, &input);
    let scale = spec.map_or(1., |spec| edit::scale(spec.unit));
    let lens = lens_field(
        host,
        id,
        key,
        |field| match field {
            Field::Number(number) => Some(number),
            _ => None,
        },
        |spares| &mut spares.number,
    );
    number
        .view(lens)
        .on_commit(number_commit(host, id, &input, item, scale))
}

fn field_element(cx: &Ctx, id: &str, key: &str, label: &str, field: &Field) -> El {
    control_field(cx.host, cx.s, cx.graph, id, key, label, field)
}

pub(crate) fn control_field(
    host: &HostRef,
    s: &Luma,
    graph: &ClipGraph,
    id: &str,
    key: &str,
    label: &str,
    field: &Field,
) -> El {
    let input = key.split('#').next().unwrap_or(key).to_owned();
    let at = id.to_owned();
    let spec = edit::spec(graph, id, &input);
    let step = scrub_step(spec.and_then(|spec| edit::suffix(spec.unit)));
    match field {
        Field::Number(number) => number_editor(host, graph, id, key, number)
            .labelled(label, step)
            .build(),
        Field::Vector(parts) => {
            let boxes = parts.iter().enumerate().zip(["U", "V", "Z"]).fold(
                row().w_full().gap(VECTOR_GAP),
                |line, ((axis, part), name)| {
                    let (commit, at, input) = (host.clone(), at.clone(), input.clone());
                    let lens = lens_field(
                        host,
                        id,
                        key,
                        move |field| match field {
                            Field::Vector(parts) => Some(&mut parts[axis]),
                            _ => None,
                        },
                        |spares| &mut spares.number,
                    );
                    let control = part
                        .view(lens)
                        .labelled(name, step)
                        .on_commit(move |s: &mut Luma, value: f64, tx: &mut Tx| {
                            let (at, input) = (at.clone(), input.clone());
                            graph_live(&commit, s, tx, move |graph| {
                                let Some(Input::Vector(mut v)) = edit::shown(graph, &at, &input)
                                else {
                                    return;
                                };
                                v[axis] = value;
                                edit::set_input(graph, &at, &input, Some(Input::Vector(v)));
                            });
                        })
                        .build();
                    line.child(el().grow(1.).min_w(0.).child(control))
                },
            );
            col()
                .w_full()
                .gap(4.)
                .child(label_line(label, None))
                .child(boxes)
        }
        Field::Color(color) => {
            let commit = host.clone();
            let lens = lens_field(
                host,
                id,
                key,
                |field| match field {
                    Field::Color(color) => Some(color),
                    _ => None,
                },
                |spares| &mut spares.color,
            );
            let swatch = color
                .view(lens)
                .on_change(
                    move |s: &mut Luma, value: luma_ui::arg::color::ColorArg, tx: &mut Tx| {
                        let rgb = value.encode().0.map(f64::from);
                        let (at, input) = (at.clone(), input.clone());
                        graph_live(&commit, s, tx, move |graph| {
                            edit::set_input(graph, &at, &input, Some(Input::Color(rgb)))
                        });
                    },
                )
                .build();
            label_line(label, Some(swatch))
        }
        Field::Strip(curve) => {
            let commit = host.clone();
            let lens = lens_field(
                host,
                id,
                key,
                |field| match field {
                    Field::Strip(curve) => Some(curve),
                    _ => None,
                },
                |spares| &mut spares.strip,
            );
            let mut view = curve.view(lens);
            if let Some(subject) = host.subject(s) {
                match coordinate(subject.graph, id).map(|(_, kind)| kind) {
                    Some(Kind::Time) => {
                        let clock = host
                            .beats(s)
                            .and_then(|beats| clock_of(subject.graph, &beats, id));
                        view = view.over_time(clock);
                    }
                    Some(Kind::Space) => {
                        let heads = host.beats(s).and_then(|beats| {
                            let cells = host.sheet(s)?.heads.cells.clone()?;
                            heads_of(subject.graph, subject.seed, &beats, &cells, id)
                        });
                        view = view.across_space(heads);
                    }
                    _ => {}
                }
            }
            view.on_change(move |s: &mut Luma, value: StripValue, tx: &mut Tx| {
                let value = match value {
                    StripValue::Number(points) => Input::Points(points),
                    StripValue::Gradient(gradient) => {
                        Input::Gradient(graph::pattern_gradient(&gradient))
                    }
                };
                let (at, input) = (at.clone(), input.clone());
                graph_live(&commit, s, tx, move |graph| {
                    edit::set_input(graph, &at, &input, Some(value.clone()))
                });
            })
            .labelled(label)
            .build()
        }
    }
}
