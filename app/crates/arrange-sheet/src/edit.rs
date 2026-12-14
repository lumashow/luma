use std::collections::BTreeSet;

use luma_patterns as p;
use p::clip_graph::{definition, ClipGraph, Input, InputType, Kind, Node, Produces, Unit};

pub fn label(graph: &ClipGraph, id: &str) -> String {
    let split = id.find(|c: char| c.is_ascii_digit()).unwrap_or(id.len());
    let (word, number) = id.split_at(split);
    match Kind::from_name(word) {
        Some(kind) if !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()) => {
            let what = graph.nodes.get(id).map_or(kind.label(), Node::label);
            format!("{what} {number}")
        }
        _ => id.to_owned(),
    }
}

pub fn output(graph: &ClipGraph) -> Option<String> {
    graph.output().map(|(id, _)| id.to_owned())
}

pub fn suffix(unit: Option<Unit>) -> Option<&'static str> {
    match unit? {
        Unit::Share => Some("%"),
        Unit::Beats => Some("beats"),
        Unit::Degrees => Some("°"),
        Unit::Metres => Some("m"),
        Unit::Hz => Some("Hz"),
        Unit::Points => Some("points"),
        Unit::Uvz | Unit::Rgb => None,
    }
}

pub fn scale(unit: Option<Unit>) -> f64 {
    if unit == Some(Unit::Share) {
        100.
    } else {
        1.
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ty {
    Number,
    Vector,
    Color,
    Shape,
    Gradient,
    Points,
    Time,
    Button,
    Coordinate,
    Values,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spec {
    pub ty: Ty,
    pub unit: Option<Unit>,
    pub range: [f64; 2],
}

fn range(unit: Option<Unit>, bounds: Option<[Option<f64>; 2]>) -> [f64; 2] {
    let wide = match unit {
        // Degrees have no wide range: an aim angle has its own, and a phase
        // takes any number and wraps.
        Some(Unit::Share) => [-4., 4.],
        Some(Unit::Beats) => [-1e4, 1e4],
        Some(Unit::Metres) => [-1e3, 1e3],
        Some(Unit::Points) => [1., 1e4],
        _ => [-1e6, 1e6],
    };
    let [low, high] = bounds.unwrap_or([None, None]);
    let low = match (low, unit) {
        // A value above 0 is at least the smallest step a field makes.
        (Some(low), Some(Unit::Beats)) if low <= 0. => wide[0],
        (Some(low), Some(Unit::Share)) if low <= 0. && high.is_none() => 0.01,
        (Some(low), _) => low,
        (None, _) => wide[0],
    };
    [low, high.unwrap_or(wide[1])]
}

pub fn spec(graph: &ClipGraph, id: &str, input: &str) -> Option<Spec> {
    let node = graph.nodes.get(id)?;
    let def = definition(node.kind).input(input)?;
    let ty = match def.ty {
        InputType::Number => Ty::Number,
        InputType::Vector => Ty::Vector,
        InputType::Color => Ty::Color,
        InputType::Shape => Ty::Shape,
        InputType::Gradient => Ty::Gradient,
        InputType::Points => Ty::Points,
        InputType::Time => Ty::Time,
        InputType::Button => Ty::Button,
        InputType::Coordinate => Ty::Coordinate,
        InputType::Values => Ty::Values,
        InputType::Constant => {
            let mut spec = landing(graph, id).unwrap_or(Spec {
                ty: Ty::Number,
                unit: None,
                range: [-1e6, 1e6],
            });
            spec.ty = match graph.value_kind(id) {
                Some("vector") => Ty::Vector,
                Some("color") => Ty::Color,
                _ => Ty::Number,
            };
            return Some(spec);
        }
        InputType::Bound => {
            let mut spec = landing(graph, id).unwrap_or(Spec {
                ty: Ty::Number,
                unit: None,
                range: [-1e6, 1e6],
            });
            spec.ty = if node.kind == Kind::Curve && node.setting("kind") == Some("vector") {
                Ty::Vector
            } else {
                Ty::Number
            };
            return Some(spec);
        }
    };
    Some(Spec {
        ty,
        unit: def.unit,
        range: range(def.unit, def.range),
    })
}

fn landing(graph: &ClipGraph, id: &str) -> Option<Spec> {
    let mut at = id.to_owned();
    // A graph that checks has no cycle; the bound keeps one from spinning.
    for _ in 0..=graph.nodes.len() {
        let (to, name) = destination(graph, &at)?;
        let spec = spec(graph, &to, &name)?;
        if spec.ty != Ty::Values {
            return Some(spec);
        }
        at = to;
    }
    None
}

/// It is the node reference's "Empty" column. `None` where empty means
/// something no value says: best fit, uniform, one fixture, same as every.
pub fn empty(graph: &ClipGraph, id: &str, input: &str) -> Option<Input> {
    let node = graph.nodes.get(id)?;
    let vector = node.setting("kind") == Some("vector");
    Some(match (node.kind, input) {
        (Kind::Color | Kind::Laser, "color") => Input::Color([1., 1., 1.]),
        (Kind::Color | Kind::Aim | Kind::Strobe | Kind::Laser, "alpha")
        | (Kind::Color | Kind::Laser, "brightness") => Input::Number(1.),
        (Kind::Aim, "direction") => Input::Vector([0., 0.766, -0.643]),
        (Kind::Aim, "target") => Input::Vector([0., 0., 0.]),
        (Kind::Aim, "yaw" | "pitch") => Input::Number(0.),
        (Kind::Strobe, "hz") => Input::Number(10.),
        (Kind::Laser, "count") => Input::Number(p::laser::DEFAULT_COUNT as f64),
        (Kind::Laser, "x" | "y" | "rotation") => Input::Number(0.),
        (Kind::Laser, "size") => Input::Number(1.),
        (Kind::Time, "delay" | "phase") | (Kind::Space, "at" | "shift") => Input::Number(0.),
        (Kind::Space, "centre") => Input::Vector([0.5; 3]),
        (Kind::Space, "scale") => Input::Number(1.),
        (Kind::Mirror, "at") => Input::Number(0.5),
        (Kind::Random, "glide" | "contrast") => Input::Number(0.),
        (Kind::Audio, "low_hz") => Input::Number(p::empty_band().0),
        (Kind::Audio, "high_hz") => Input::Number(p::empty_band().1),
        (Kind::Curve, "shape") => Input::Points(preset_curve("Ramp up")),
        (Kind::Curve, "low") if !vector => Input::Number(0.),
        (Kind::Curve, "high") if !vector => Input::Number(1.),
        (Kind::Mask, "soft" | "low") => Input::Number(0.),
        (Kind::Mask, "high") => Input::Number(1.),
        _ => return None,
    })
}

pub fn empty_note(node: &Node, input: &str) -> &'static str {
    match (node.kind, input) {
        (_, "direction") => "Best fit",
        (Kind::Random, "scale") => "Uniform",
        (Kind::Group, "size") => "One fixture",
        (Kind::Time, "every") => "Once",
        (Kind::Time, "duration") if node.inputs.contains_key("every") => "Same as every",
        (Kind::Time, "duration") => "Whole pattern",
        (Kind::Curve, "gradient") => "Needs colors",
        (Kind::Curve, _) => "Needs a value",
        (Kind::Mask, "start" | "end") => "Open",
        _ => "Empty",
    }
}

pub fn first_value(graph: &ClipGraph, id: &str, input: &str) -> Option<Input> {
    let spec = spec(graph, id, input)?;
    let node = graph.nodes.get(id)?;
    Some(match spec.ty {
        Ty::Number => Input::Number(match (node.kind, input) {
            (Kind::Time, "duration") => match node.inputs.get("every") {
                Some(Input::Number(every)) => *every,
                _ => 1.,
            },
            (Kind::Random, "scale") => 0.5,
            (Kind::Mask, "start") => 0.,
            (Kind::Mask, "end") => 1.,
            _ => 1.,
        }),
        Ty::Vector if spec.unit == Some(Unit::Metres) => Input::Vector([0., 0., 0.]),
        Ty::Vector if spec.unit == Some(Unit::Share) => Input::Vector([0.5; 3]),
        Ty::Vector => Input::Vector([1., 0., 0.]),
        Ty::Color => Input::Color([1., 1., 1.]),
        Ty::Shape => Input::Points(preset_curve("Ramp up")),
        Ty::Gradient => Input::Gradient(gradient(&[([0., 0., 0.], 0.), ([1., 1., 1.], 1.)])),
        Ty::Points | Ty::Time | Ty::Button | Ty::Coordinate | Ty::Values => return None,
    })
}

pub fn shown(graph: &ClipGraph, id: &str, input: &str) -> Option<Input> {
    let node = graph.nodes.get(id)?;
    match node.inputs.get(input) {
        Some(Input::Wire(_) | Input::List(_)) => None,
        Some(Input::Vector(v) | Input::Color(v)) if node.kind == Kind::Value => {
            Some(match graph.value_kind(id) {
                Some("color") => Input::Color(*v),
                _ => Input::Vector(*v),
            })
        }
        Some(value) => Some(value.clone()),
        None => empty(graph, id, input),
    }
}

pub fn references(graph: &ClipGraph, target: &str) -> Vec<(String, String)> {
    graph
        .nodes
        .iter()
        .flat_map(|(id, node)| {
            node.wires()
                .filter(|(_, from)| *from == target)
                .map(move |(name, _)| (id.clone(), name.to_owned()))
        })
        .collect()
}

pub fn wires_in_order(graph: &ClipGraph) -> Vec<(String, String, String)> {
    fn walk(
        graph: &ClipGraph,
        id: &str,
        seen: &mut BTreeSet<String>,
        wires: &mut Vec<(String, String, String)>,
    ) {
        if !seen.insert(id.to_owned()) {
            return;
        }
        let Some(node) = graph.nodes.get(id) else {
            return;
        };
        for (name, _) in &definition(node.kind).inputs {
            for to in node.inputs.get(*name).into_iter().flat_map(Input::sources) {
                wires.push((id.to_owned(), (*name).to_owned(), to.to_owned()));
                walk(graph, to, seen, wires);
            }
        }
    }
    let mut wires = Vec::new();
    if let Some(root) = output(graph) {
        walk(graph, &root, &mut BTreeSet::new(), &mut wires);
    }
    wires
}

pub fn destination(graph: &ClipGraph, id: &str) -> Option<(String, String)> {
    wires_in_order(graph)
        .into_iter()
        .find(|(_, _, to)| to == id)
        .map(|(from, name, _)| (from, name))
        .or_else(|| references(graph, id).into_iter().next())
}

fn upstream(graph: &ClipGraph, id: &str) -> BTreeSet<String> {
    let mut reached = BTreeSet::new();
    let mut stack = vec![id.to_owned()];
    while let Some(at) = stack.pop() {
        if !reached.insert(at.clone()) {
            continue;
        }
        if let Some(node) = graph.nodes.get(&at) {
            stack.extend(node.wires().map(|(_, from)| from.to_owned()));
        }
    }
    reached
}

pub fn prune(graph: &mut ClipGraph) {
    let Some(root) = output(graph) else {
        return;
    };
    let keep = upstream(graph, &root);
    graph.nodes.retain(|id, _| keep.contains(id));
}

/// Clips of one shape are edited together.
pub fn shape(graph: &ClipGraph) -> String {
    signature(graph, false)
}

/// An input that gains or loses its value is a new widget.
pub fn layout(graph: &ClipGraph) -> String {
    signature(graph, true)
}

fn signature(graph: &ClipGraph, values: bool) -> String {
    let mut out = String::new();
    for (id, node) in &graph.nodes {
        out.push_str(&format!("{id}:{}", node.kind.name()));
        for (name, setting) in &node.settings {
            out.push_str(&format!(" {name}={setting}"));
        }
        for (name, input) in &node.inputs {
            match input {
                Input::Wire(to) => out.push_str(&format!(" {name}<{to}")),
                Input::List(items) => {
                    out.push_str(&format!(" {name}["));
                    for item in items {
                        match item.source() {
                            Some(to) => out.push_str(&format!("<{to}")),
                            None => out.push('#'),
                        }
                    }
                    out.push(']');
                }
                _ if values => out.push_str(&format!(" {name}")),
                _ => {}
            }
        }
        out.push(';');
    }
    out
}

pub const SOURCES: [Kind; 6] = [
    Kind::Time,
    Kind::Space,
    Kind::Random,
    Kind::Audio,
    Kind::Control,
    Kind::Button,
];

pub fn source_label(kind: Kind) -> &'static str {
    match kind {
        Kind::Time => "Over time",
        Kind::Space => "Over space",
        other => other.label(),
    }
}

pub fn sources(graph: &ClipGraph, id: &str, input: &str) -> Vec<Kind> {
    let one = one_value_for_all(graph, id, input);
    SOURCES
        .into_iter()
        .filter(|kind| !(one && kind.varies_over_points()))
        .collect()
}

/// An input that takes one value for all points refuses a wire that
/// varies over points, and so does every input upstream of it, up to a
/// shaper: what a shaper gives is points, not a value.
fn one_value_for_all(graph: &ClipGraph, id: &str, input: &str) -> bool {
    let mut seen = BTreeSet::new();
    let mut stack = vec![(id.to_owned(), input.to_owned())];
    while let Some((at, name)) = stack.pop() {
        let Some(node) = graph.nodes.get(&at) else {
            continue;
        };
        let definition = definition(node.kind);
        if definition.input(&name).is_some_and(|def| def.time_only) {
            return true;
        }
        if definition.output != Produces::Points && seen.insert(at.clone()) {
            stack.extend(references(graph, &at));
        }
    }
    false
}

fn varies_over_points(graph: &ClipGraph, id: &str) -> bool {
    let mut seen = BTreeSet::new();
    let mut stack = vec![id.to_owned()];
    while let Some(at) = stack.pop() {
        let Some(node) = graph.nodes.get(&at) else {
            continue;
        };
        if node.kind.varies_over_points() {
            return true;
        }
        if definition(node.kind).output != Produces::Points && seen.insert(at.clone()) {
            stack.extend(node.wires().map(|(_, from)| from.to_owned()));
        }
    }
    false
}

pub const SHAPERS: [Kind; 4] = [Kind::Mirror, Kind::Shuffle, Kind::Group, Kind::Split];

pub fn set_input(graph: &mut ClipGraph, id: &str, input: &str, value: Option<Input>) {
    let Some(node) = graph.nodes.get_mut(id) else {
        return;
    };
    match value {
        Some(value) => node.inputs.insert(input.to_owned(), value),
        None => node.inputs.remove(input),
    };
    prune(graph);
}

pub fn set_setting(graph: &mut ClipGraph, id: &str, name: &str, value: &str) {
    let Some(node) = graph.nodes.get_mut(id) else {
        return;
    };
    let wrap = node.setting("wrap").map(str::to_owned);
    let was = node.settings.insert(name.to_owned(), value.to_owned());
    if node.kind == Kind::Space && name == "kind" {
        let wraps = |kind: Option<&str>| if kind == Some("angle") { "yes" } else { "no" };
        if wrap.as_deref() == Some(wraps(was.as_deref())) {
            node.settings
                .insert("wrap".into(), wraps(Some(value)).into());
        }
    }
}

fn add(graph: &mut ClipGraph, node: Node) -> String {
    let id = graph.next_id(node.kind);
    graph.nodes.insert(id.clone(), node);
    id
}

pub fn gradient(stops: &[([f64; 3], f64)]) -> p::Gradient {
    p::Gradient {
        stops: stops
            .iter()
            .map(|(color, t)| p::ColorStop {
                t: *t,
                color: *color,
                alpha: 1.,
            })
            .collect(),
    }
}

fn turned_up(v: [f64; 3], degrees: f64) -> [f64; 3] {
    let length = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if length < 1e-9 {
        return [0., 0., 1.];
    }
    let n = v.map(|c| c / length);
    let up = [-n[2] * n[0], -n[2] * n[1], 1. - n[2] * n[2]];
    let norm = (up[0] * up[0] + up[1] * up[1] + up[2] * up[2]).sqrt();
    let up = if norm < 1e-6 {
        [0., 1., 0.]
    } else {
        up.map(|c| c / norm)
    };
    let (sin, cos) = degrees.to_radians().sin_cos();
    [0, 1, 2].map(|i| (cos * n[i] + sin * up[i]) * length)
}

pub fn preset_curve(name: &str) -> p::Envelope {
    crate::graph::presets::curve(name)
        .unwrap_or_else(|| p::Envelope::linear(vec![[0., 0.], [1., 1.]]))
}

fn curve(kind: &str, shape: &str) -> Node {
    Node::new(Kind::Curve)
        .with_setting("kind", kind)
        .with_input("shape", preset_curve(shape))
}

/// It follows the defaults table of spec 7.2, so the effect shows at once.
fn promoted(spec: Spec, current: Option<&Input>) -> Node {
    let now = match current {
        Some(Input::Number(v)) => Some(*v),
        _ => None,
    };
    let bounds = |shape: &str, low: f64, high: f64| {
        curve("number", shape)
            .with_input("low", low)
            .with_input("high", high)
    };
    match (spec.ty, spec.unit) {
        (Ty::Color, _) => {
            let color = match current {
                Some(Input::Color(color)) => *color,
                _ => [1., 1., 1.],
            };
            curve("color", "Ramp up")
                .with_input("gradient", gradient(&[([0., 0., 0.], 0.), (color, 1.)]))
        }
        (Ty::Vector, unit) => {
            let v = match current {
                Some(Input::Vector(v)) => *v,
                _ => [1., 0., 0.],
            };
            let (low, high) = if unit == Some(Unit::Metres) {
                (v.map(|c| c - 1.), v.map(|c| c + 1.))
            } else {
                (v, turned_up(v, 30.))
            };
            curve("vector", "Ramp up")
                .with_input("low", Input::Vector(low))
                .with_input("high", Input::Vector(high))
        }
        (_, Some(Unit::Share)) => {
            let v = now.unwrap_or(1.);
            bounds("Ramp up", 0., if v == 0. { 1. } else { v })
        }
        (_, Some(Unit::Degrees)) => bounds("Sine", -30., 30.),
        (_, Some(Unit::Beats)) => {
            let v = now.unwrap_or(1.).max(1. / 32.);
            bounds("Ramp down", v / 2., v)
        }
        (_, Some(Unit::Metres)) => {
            let v = now.unwrap_or(0.);
            bounds("Ramp up", v - 1., v + 1.)
        }
        (_, Some(Unit::Hz)) => {
            let v = now.unwrap_or(10.);
            let [lo, hi] = spec.range;
            bounds("Ramp up", (v / 2.).max(lo), (v * 2.).min(hi))
        }
        (_, Some(Unit::Points)) => bounds("Ramp up", 1., now.unwrap_or(1.).max(2.)),
        _ => bounds("Ramp up", 0., 1.),
    }
}

pub fn promote(graph: &mut ClipGraph, id: &str, input: &str, source: Kind) -> Option<Input> {
    let spec = spec(graph, id, input)?;
    let held = graph
        .nodes
        .get(id)?
        .inputs
        .get(input)
        .filter(|held| !matches!(held, Input::Wire(_) | Input::List(_)))
        .cloned();
    if spec.ty == Ty::Color && source == Kind::Control {
        let live = add(
            graph,
            Node::new(Kind::Control).with_setting("kind", "color"),
        );
        link(graph, id, input, &live);
        return held;
    }
    let current = shown(graph, id, input);
    let curve = match (graph.nodes[id].kind, input) {
        (Kind::Space, "shift") => {
            // A shift that moves slides the shape in from wholly before the
            // axis to past its end: from minus its scale to 1.
            let scale = match shown(graph, id, "scale") {
                Some(Input::Number(scale)) => scale,
                _ => 1.,
            };
            curve("number", "Ramp up")
                .with_input("low", -scale)
                .with_input("high", 1.)
        }
        // A phase is in degrees as an aim angle is, but it wraps at 360: a
        // phase that moves spreads the heads over half an event.
        (Kind::Time, "phase") => curve("number", "Ramp up")
            .with_input("low", 0.)
            .with_input("high", 180.),
        _ => promoted(spec, current.as_ref()),
    };
    let x = add_source(graph, source);
    let curve = add(graph, curve.with_input("x", Input::wire(x)));
    link(graph, id, input, &curve);
    held
}

/// A new random reads a new time with events every four beats, so it draws
/// anew as one did before it took a clock.
fn add_source(graph: &mut ClipGraph, source: Kind) -> String {
    let mut node = Node::new(source);
    if source == Kind::Random {
        let time = add(graph, Node::new(Kind::Time).with_input("every", 4.));
        node = node.with_input("time", Input::wire(time));
    }
    add(graph, node)
}

pub fn recoordinate(graph: &mut ClipGraph, curve: &str, source: Kind) {
    let x = add_source(graph, source);
    if let Some(node) = graph.nodes.get_mut(curve) {
        node.inputs.insert("x".into(), Input::wire(x));
    }
    prune(graph);
}

pub fn insert(graph: &mut ClipGraph, id: &str, input: &str, kind: Kind) {
    let mut new = Node::new(kind);
    if kind == Kind::Time {
        new.inputs.insert("every".into(), Input::Number(1.));
    }
    let new = add(graph, new);
    link(graph, id, input, &new);
}

/// A time that comes to count a button's presses counts no beats: its
/// every becomes how long each press lasts.
pub fn link(graph: &mut ClipGraph, id: &str, input: &str, target: &str) {
    let listed = spec(graph, id, input).is_some_and(|spec| spec.ty == Ty::Values);
    if let Some(node) = graph.nodes.get_mut(id) {
        if (node.kind, input) == (Kind::Time, "on") {
            if let Some(every) = node.inputs.remove("every") {
                node.inputs.entry("duration".into()).or_insert(every);
            }
        }
        match node.inputs.get_mut(input) {
            Some(Input::List(items)) if listed => items.push(Input::wire(target)),
            _ if listed => {
                node.inputs
                    .insert(input.to_owned(), Input::List(vec![Input::wire(target)]));
            }
            _ => {
                node.inputs.insert(input.to_owned(), Input::wire(target));
            }
        }
    }
    prune(graph);
}

/// The checker says which names a node may take; a name another node has
/// is refused here, since ids are the map's keys.
pub fn rename(graph: &mut ClipGraph, from: &str, to: &str) -> Result<(), String> {
    if from == to {
        return Ok(());
    }
    if graph.nodes.contains_key(to) {
        return Err(format!("Another node is named {to}"));
    }
    let mut renamed = graph.clone();
    let Some(node) = renamed.nodes.remove(from) else {
        return Err(format!("No node is named {from}"));
    };
    renamed.nodes.insert(to.to_owned(), node);
    for node in renamed.nodes.values_mut() {
        for input in node.inputs.values_mut() {
            let items = match input {
                Input::List(items) => items.as_mut_slice(),
                one => std::slice::from_mut(one),
            };
            for item in items {
                if item.source() == Some(from) {
                    *item = Input::wire(to);
                }
            }
        }
    }
    renamed.check().map_err(|error| {
        let error = error.to_string();
        let error = error.strip_prefix("graph: ").unwrap_or(&error);
        let mut chars = error.chars();
        chars.next().map_or_else(String::new, |first| {
            first.to_uppercase().chain(chars).collect()
        })
    })?;
    *graph = renamed;
    Ok(())
}

/// Whether an input can be multiplied ([`multiply`]): a number, or a
/// vector or color that a value node feeds, since a math node's items are
/// numbers and value wires.
pub fn can_multiply(graph: &ClipGraph, id: &str, input: &str) -> bool {
    let wired = graph
        .nodes
        .get(id)
        .and_then(|node| node.inputs.get(input))
        .and_then(Input::source)
        .is_some();
    match spec(graph, id, input).map(|spec| spec.ty) {
        Some(Ty::Number) => true,
        Some(Ty::Vector | Ty::Color) => wired,
        _ => false,
    }
}

pub fn multiply(graph: &mut ClipGraph, id: &str, input: &str) {
    if !can_multiply(graph, id, input) {
        return;
    }
    let held = graph
        .nodes
        .get(id)
        .and_then(|node| node.inputs.get(input).cloned())
        .or_else(|| shown(graph, id, input));
    if let Some(product) = held.as_ref().and_then(Input::source).filter(|to| {
        graph
            .nodes
            .get(*to)
            .is_some_and(|node| node.kind == Kind::Math && node.setting("op") == Some("*"))
            && references(graph, to).len() == 1
    }) {
        let product = product.to_owned();
        if let Some(Input::List(items)) = graph
            .nodes
            .get_mut(&product)
            .and_then(|node| node.inputs.get_mut("values"))
        {
            items.push(Input::Number(1.));
        }
        return;
    }
    let first = match held {
        Some(item @ (Input::Number(_) | Input::Wire(_))) => item,
        _ => Input::Number(1.),
    };
    let math = add(
        graph,
        Node::new(Kind::Math)
            .with_setting("op", "*")
            .with_input("values", Input::List(vec![first, Input::Number(1.)])),
    );
    if let Some(node) = graph.nodes.get_mut(id) {
        node.inputs.insert(input.to_owned(), Input::wire(math));
    }
}

pub fn add_item(graph: &mut ClipGraph, id: &str, input: &str) {
    let Some(node) = graph.nodes.get_mut(id) else {
        return;
    };
    match node.inputs.get_mut(input) {
        Some(Input::List(items)) => items.push(Input::Number(1.)),
        _ => {
            node.inputs
                .insert(input.to_owned(), Input::List(vec![Input::Number(1.)]));
        }
    }
}

pub fn set_item(graph: &mut ClipGraph, id: &str, input: &str, index: usize, value: Input) {
    if let Some(Input::List(items)) = graph
        .nodes
        .get_mut(id)
        .and_then(|node| node.inputs.get_mut(input))
    {
        if let Some(item) = items.get_mut(index) {
            *item = value;
        }
    }
}

pub fn remove_item(graph: &mut ClipGraph, id: &str, input: &str, index: usize) {
    if let Some(Input::List(items)) = graph
        .nodes
        .get_mut(id)
        .and_then(|node| node.inputs.get_mut(input))
    {
        if index < items.len() {
            items.remove(index);
        }
    }
    settle(graph, id);
    prune(graph);
}

/// A number cannot stand for a vector or a color, so such an input goes
/// empty too.
fn settle(graph: &mut ClipGraph, math: &str) {
    let Some(node) = graph.nodes.get(math).filter(|node| node.kind == Kind::Math) else {
        return;
    };
    let items = match node.inputs.get("values") {
        Some(Input::List(items)) => items.clone(),
        Some(one) => vec![one.clone()],
        None => Vec::new(),
    };
    if items.len() >= 2 {
        return;
    }
    let item = items.into_iter().next();
    for (to, name) in references(graph, math) {
        let number_only =
            spec(graph, &to, &name).is_some_and(|spec| matches!(spec.ty, Ty::Vector | Ty::Color));
        let item = item
            .clone()
            .filter(|item| !(number_only && matches!(item, Input::Number(_))));
        let Some(node) = graph.nodes.get_mut(&to) else {
            continue;
        };
        match (node.inputs.get_mut(&name), item) {
            (Some(Input::List(list)), item) => {
                let at = list.iter().position(|it| it.source() == Some(math));
                if let Some(at) = at {
                    match item {
                        Some(item) => list[at] = item,
                        None => {
                            list.remove(at);
                        }
                    }
                }
            }
            (_, Some(item)) => {
                node.inputs.insert(name, item);
            }
            (_, None) => {
                node.inputs.remove(&name);
            }
        }
    }
    graph.nodes.remove(math);
}

pub fn link_candidates(graph: &ClipGraph, id: &str, input: &str) -> Vec<String> {
    let Some(spec) = spec(graph, id, input) else {
        return Vec::new();
    };
    let held: Vec<&str> = graph
        .nodes
        .get(id)
        .and_then(|node| node.inputs.get(input))
        .into_iter()
        .flat_map(Input::sources)
        .collect();
    let one = one_value_for_all(graph, id, input);
    graph
        .ids_in_order()
        .into_iter()
        .filter(|target| !held.contains(target) && !upstream(graph, target).contains(id))
        .filter(|target| !(one && varies_over_points(graph, target)))
        // A value already wired keeps one unit.
        .filter(|target| {
            graph.nodes[*target].kind != Kind::Value
                || spec.ty == Ty::Values
                || landing(graph, target).is_none_or(|landed| landed.unit == spec.unit)
        })
        .filter(|target| {
            let node = &graph.nodes[*target];
            let value = graph.value_kind(target);
            if graph
                .nodes
                .get(id)
                .and_then(|n| definition(n.kind).input(input))
                .is_some_and(|def| def.fixed)
            {
                return false;
            }
            match spec.ty {
                Ty::Number => value == Some("number"),
                Ty::Vector => value == Some("vector"),
                Ty::Color => value == Some("color"),
                Ty::Values => value.is_some(),
                Ty::Points => SHAPERS.contains(&node.kind),
                Ty::Time => node.kind == Kind::Time,
                Ty::Button => node.kind == Kind::Button,
                Ty::Coordinate => SOURCES.contains(&node.kind) && !node.is_live_color(),
                Ty::Shape | Ty::Gradient => false,
            }
        })
        .map(str::to_owned)
        .collect()
}

/// A curve's or mask's `x` has no value to go back to, so taking its
/// source away takes the node too.
fn needs_wire(graph: &ClipGraph, id: &str, input: &str) -> bool {
    spec(graph, id, input).is_some_and(|spec| spec.ty == Ty::Coordinate)
}

pub fn delete(
    graph: &mut ClipGraph,
    id: &str,
    restore: impl Fn(&ClipGraph, &str, &str) -> Option<Input>,
) {
    if graph.nodes.get(id).is_none_or(|node| node.kind.is_output()) {
        return;
    }
    let mut doomed = vec![id.to_owned()];
    while let Some(at) = doomed.pop() {
        let value = graph
            .nodes
            .get(&at)
            .filter(|node| node.kind == Kind::Value)
            .and_then(|node| node.inputs.get("value").cloned());
        for (to, input) in references(graph, &at) {
            if needs_wire(graph, &to, &input) {
                doomed.push(to);
                continue;
            }
            if let Some(value) = &value {
                let value = match (value, spec(graph, &to, &input).map(|spec| spec.ty)) {
                    (Input::Vector(v), Some(Ty::Color)) => Input::Color(*v),
                    (Input::Color(v), Some(Ty::Vector)) => Input::Vector(*v),
                    (value, _) => value.clone(),
                };
                let node = graph.nodes.get_mut(&to).expect("a reference");
                let held = node.inputs.get_mut(&input).expect("a reference");
                let items = match held {
                    Input::List(items) => items.as_mut_slice(),
                    one => std::slice::from_mut(one),
                };
                for item in items {
                    if item.source() == Some(at.as_str()) {
                        *item = value.clone();
                    }
                }
                continue;
            }
            if let Some(Input::List(items)) = graph
                .nodes
                .get_mut(&to)
                .and_then(|node| node.inputs.get_mut(&input))
            {
                items.retain(|item| item.source() != Some(at.as_str()));
                settle(graph, &to);
                continue;
            }
            let back = restore(graph, &to, &input);
            if let Some(node) = graph.nodes.get_mut(&to) {
                match back {
                    Some(value) => node.inputs.insert(input, value),
                    None => node.inputs.remove(&input),
                };
            }
        }
        graph.nodes.remove(&at);
    }
    prune(graph);
}

pub fn accepts(graph: &ClipGraph, id: &str, input: &str, kind: Kind) -> bool {
    let Some(spec) = spec(graph, id, input) else {
        return false;
    };
    if graph
        .nodes
        .get(id)
        .and_then(|n| definition(n.kind).input(input))
        .is_some_and(|def| def.fixed)
    {
        return false;
    }
    match spec.ty {
        Ty::Number | Ty::Vector | Ty::Color | Ty::Values if kind == Kind::Value => true,
        Ty::Number | Ty::Vector | Ty::Color if kind == Kind::Math => can_multiply(graph, id, input),
        Ty::Number | Ty::Values if kind == Kind::Mask => true,
        Ty::Number | Ty::Vector | Ty::Color | Ty::Values => {
            sources(graph, id, input).contains(&kind) || kind == Kind::Curve
        }
        Ty::Coordinate => sources(graph, id, input).contains(&kind),
        Ty::Points => SHAPERS.contains(&kind),
        Ty::Time => kind == Kind::Time,
        Ty::Button => kind == Kind::Button,
        Ty::Shape | Ty::Gradient => false,
    }
}

pub fn attach(graph: &mut ClipGraph, id: &str, input: &str, kind: Kind) -> Option<Option<Input>> {
    if !accepts(graph, id, input, kind) {
        return None;
    }
    let ty = spec(graph, id, input)?.ty;
    Some(match ty {
        Ty::Number | Ty::Vector | Ty::Color | Ty::Values if kind == Kind::Value => {
            let held = graph
                .nodes
                .get(id)?
                .inputs
                .get(input)
                .filter(|held| !matches!(held, Input::Wire(_) | Input::List(_)))
                .cloned();
            let value = match ty {
                Ty::Values => Input::Number(1.),
                _ => shown(graph, id, input).or_else(|| first_value(graph, id, input))?,
            };
            let value = add(graph, Node::new(Kind::Value).with_input("value", value));
            link(graph, id, input, &value);
            held
        }
        Ty::Number | Ty::Vector | Ty::Color if kind == Kind::Math => {
            let held = graph
                .nodes
                .get(id)?
                .inputs
                .get(input)
                .filter(|held| !matches!(held, Input::Wire(_)))
                .cloned();
            multiply(graph, id, input);
            held
        }
        Ty::Number | Ty::Values if kind == Kind::Mask => {
            let held = graph
                .nodes
                .get(id)?
                .inputs
                .get(input)
                .filter(|held| !matches!(held, Input::Wire(_) | Input::List(_)))
                .cloned();
            let source = add(graph, Node::new(Kind::Time));
            let mask = add(
                graph,
                Node::new(Kind::Mask).with_input("x", Input::wire(source)),
            );
            link(graph, id, input, &mask);
            held
        }
        Ty::Number | Ty::Vector | Ty::Color | Ty::Values => {
            let source = if kind == Kind::Curve {
                Kind::Time
            } else {
                kind
            };
            promote(graph, id, input, source)
        }
        Ty::Coordinate => {
            recoordinate(graph, id, kind);
            None
        }
        _ => {
            insert(graph, id, input, kind);
            None
        }
    })
}

/// The canvas's columns, right to left: the output alone, then each card
/// in the column one past the farthest card it feeds, so every wire runs
/// left to right. Within a column, cards follow the rows they feed in the
/// column nearest them, and a math node's items in their order, so wires
/// cross as little as the order allows. The same graph always gives the
/// same columns.
pub fn columns(graph: &ClipGraph) -> Vec<Vec<String>> {
    let Some(root) = output(graph) else {
        return Vec::new();
    };
    let mut depth: std::collections::BTreeMap<String, usize> = [(root.clone(), 0)].into();
    // A graph that checks has no cycle; the bound keeps one from spinning.
    for _ in 0..=graph.nodes.len() {
        let mut changed = false;
        for (id, node) in &graph.nodes {
            let Some(&at) = depth.get(id) else {
                continue;
            };
            for (_, from) in node.wires() {
                if !graph.nodes.contains_key(from) {
                    continue;
                }
                if depth.get(from).is_none_or(|&d| d < at + 1) {
                    depth.insert(from.to_owned(), at + 1);
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
    let count = depth.values().max().map_or(0, |deepest| deepest + 1);
    let mut columns: Vec<Vec<String>> = vec![Vec::new(); count];
    columns[0].push(root);
    for column in 1..count {
        let mut keyed: Vec<((usize, usize, usize, usize), String)> = graph
            .ids_in_order()
            .into_iter()
            .filter(|id| depth.get(*id) == Some(&column))
            .map(|id| {
                let key = references(graph, id)
                    .into_iter()
                    .filter_map(|(to, input)| {
                        let at = *depth.get(&to)?;
                        let row = columns[at].iter().position(|placed| *placed == to)?;
                        let node = graph.nodes.get(&to)?;
                        let slot = definition(node.kind)
                            .inputs
                            .iter()
                            .position(|(name, _)| *name == input)?;
                        let item = match node.inputs.get(&input) {
                            Some(Input::List(items)) => items
                                .iter()
                                .position(|item| item.source() == Some(id))
                                .unwrap_or(0),
                            _ => 0,
                        };
                        Some((column - at, row, slot, item))
                    })
                    .min()
                    .unwrap_or((usize::MAX, 0, 0, 0));
                (key, id.to_owned())
            })
            .collect();
        keyed.sort_by(|a, b| a.0.cmp(&b.0));
        columns[column] = keyed.into_iter().map(|(_, id)| id).collect();
    }
    columns
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wash() -> ClipGraph {
        ClipGraph::new([("color1".to_owned(), Node::new(Kind::Color))])
    }

    fn wired(graph: &ClipGraph, id: &str, input: &str) -> String {
        graph.nodes[id].inputs[input].source().unwrap().to_owned()
    }

    #[test]
    fn labels_read_as_what_the_node_is_and_its_number() {
        let mut graph = ClipGraph::default();
        let live = add(
            &mut graph,
            Node::new(Kind::Control).with_setting("kind", "color"),
        );
        let fader = add(&mut graph, Node::new(Kind::Control));
        assert_eq!(label(&graph, "curve2"), "Curve 2");
        assert_eq!(label(&graph, "color1"), "Color 1");
        assert_eq!(label(&graph, &live), format!("Live color {}", &live[7..]));
        assert_eq!(label(&graph, &fader), format!("Fader {}", &fader[7..]));
        for named in ["cut", "bloom_far", "cut2", "curve2b", "curve_2"] {
            assert_eq!(label(&graph, named), named);
        }
    }

    #[test]
    fn a_new_control_on_a_color_input_is_a_live_color() {
        let mut graph = wash();
        attach(&mut graph, "color1", "color", Kind::Control).expect("a control feeds a color");
        let live = wired(&graph, "color1", "color");
        assert!(graph.nodes[&live].is_live_color(), "wired straight in");
        assert_eq!(label(&graph, &live), format!("Live color {}", &live[7..]));
    }

    #[test]
    fn a_fader_on_a_clock_is_its_speed() {
        let mut graph = wash();
        promote(&mut graph, "color1", "brightness", Kind::Time);
        let curve = wired(&graph, "color1", "brightness");
        let time = wired(&graph, &curve, "x");
        attach(&mut graph, &time, "every", Kind::Control).expect("a fader feeds every");
        let speed = wired(&graph, &time, "every");
        assert_eq!(graph.nodes[&wired(&graph, &speed, "x")].kind, Kind::Control);
        assert!(graph.check().is_ok(), "{:?}", graph.check());
    }

    #[test]
    fn a_rename_moves_every_wire_and_refuses_what_the_checker_refuses() {
        let mut graph = wash();
        promote(&mut graph, "color1", "brightness", Kind::Time);
        let curve = wired(&graph, "color1", "brightness");
        link(&mut graph, "color1", "alpha", &curve);
        multiply(&mut graph, "color1", "brightness");
        let product = wired(&graph, "color1", "brightness");
        let before = graph.clone();
        for bad in ["time", "2x", "class", "a-b", &"x".repeat(33), "color1"] {
            assert!(rename(&mut graph, &curve, bad).is_err(), "{bad}");
            assert_eq!(graph, before, "{bad} left the graph as it was");
        }
        rename(&mut graph, &curve, "cut").unwrap();
        assert!(!graph.nodes.contains_key(&curve));
        assert_eq!(wired(&graph, "color1", "alpha"), "cut");
        let Some(Input::List(items)) = graph.nodes[&product].inputs.get("values") else {
            panic!("a product");
        };
        assert_eq!(items[0].source(), Some("cut"));
        assert!(graph.check().is_ok(), "{:?}", graph.check());
        promote(&mut graph, "color1", "alpha", Kind::Time);
        assert_eq!(wired(&graph, "color1", "alpha"), "curve1");
    }

    #[test]
    fn a_space_shows_no_shift_at_scale_one_and_a_moving_shift_sweeps_through() {
        let mut graph = chase();
        let curve = wired(&graph, "color1", "brightness");
        let space = wired(&graph, &curve, "x");
        let number = |graph: &ClipGraph, id: &str, input: &str| match shown(graph, id, input) {
            Some(Input::Number(v)) => v,
            other => panic!("{id}.{input}: {other:?}"),
        };
        assert_eq!(number(&graph, &space, "shift"), 0.);
        assert_eq!(number(&graph, &space, "scale"), 1.);
        set_input(&mut graph, &space, "scale", Some(Input::Number(0.25)));
        promote(&mut graph, &space, "shift", Kind::Time);
        assert!(graph.check().is_ok(), "{:?}", graph.check());
        let sweep = wired(&graph, &space, "shift");
        assert!(number(&graph, &sweep, "low") <= -0.25);
        assert!(number(&graph, &sweep, "high") >= 1.);
    }

    #[test]
    fn a_moving_phase_ramps_over_half_an_event_and_an_aim_angle_swings_about_zero() {
        let bounds = |graph: &ClipGraph, curve: &str| {
            ["low", "high"].map(|bound| match shown(graph, curve, bound) {
                Some(Input::Number(v)) => v,
                other => panic!("{curve}.{bound}: {other:?}"),
            })
        };
        let mut graph = wash();
        promote(&mut graph, "color1", "brightness", Kind::Time);
        let time = wired(&graph, &wired(&graph, "color1", "brightness"), "x");
        // A phase is degrees with no clamp: it wraps, so 450 and -90 are
        // phases too.
        let phase = spec(&graph, &time, "phase").unwrap();
        assert_eq!(phase.unit, Some(Unit::Degrees));
        assert!(phase.range[0] <= -90. && phase.range[1] >= 450.);
        promote(&mut graph, &time, "phase", Kind::Space);
        assert!(graph.check().is_ok(), "{:?}", graph.check());
        let sweep = wired(&graph, &time, "phase");
        assert_eq!(bounds(&graph, &sweep), [0., 180.]);
        assert_eq!(
            graph.nodes[&sweep].inputs.get("shape"),
            Some(&Input::Points(preset_curve("Ramp up")))
        );
        let mut aim = ClipGraph::new([("aim1".to_owned(), Node::new(Kind::Aim))]);
        promote(&mut aim, "aim1", "yaw", Kind::Time);
        let [low, high] = bounds(&aim, &wired(&aim, "aim1", "yaw"));
        assert!(low < 0. && high > 0. && low == -high, "{low}..{high}");
    }

    #[test]
    fn over_time_adds_a_time_and_a_curve_and_unwire_takes_both_back() {
        let mut graph = wash();
        let held = promote(&mut graph, "color1", "brightness", Kind::Time);
        assert_eq!(graph.nodes.len(), 3);
        let curve = wired(&graph, "color1", "brightness");
        assert_eq!(graph.nodes[&wired(&graph, &curve, "x")].kind, Kind::Time);
        // The ramp ends at the value it replaced, so the clip still lights.
        assert_eq!(
            graph.nodes[&curve].inputs.get("high"),
            Some(&Input::Number(1.))
        );
        assert!(graph.check().is_ok(), "{:?}", graph.check());
        set_input(&mut graph, "color1", "brightness", held);
        assert_eq!(graph.nodes.len(), 1);
    }

    #[test]
    fn a_value_input_offers_exactly_the_promotions_that_check() {
        for output in [Kind::Color, Kind::Aim, Kind::Strobe, Kind::Laser] {
            for (input, def) in &definition(output).inputs {
                if def.ty.is_wire_only() || def.ty.is_value_only() || def.fixed {
                    continue;
                }
                let id = format!("{}1", output.name());
                let graph = ClipGraph::new([(id.clone(), Node::new(output))]);
                let offered = sources(&graph, &id, input);
                for source in SOURCES {
                    let mut promoted = graph.clone();
                    promote(&mut promoted, &id, input, source);
                    assert_eq!(
                        offered.contains(&source),
                        promoted.check().is_ok(),
                        "{output:?}.{input} over {source:?}: {:?}",
                        promoted.check()
                    );
                }
            }
        }
    }

    #[test]
    fn what_feeds_one_value_for_all_points_is_never_offered_what_varies_over_points() {
        let mut graph = ClipGraph::new([("aim1".to_owned(), Node::new(Kind::Aim))]);
        promote(&mut graph, "aim1", "centre", Kind::Time);
        promote(&mut graph, "aim1", "direction", Kind::Space);
        let centre = wired(&graph, "aim1", "centre");
        let across = wired(&graph, "aim1", "direction");
        assert!(graph.check().is_ok(), "{:?}", graph.check());
        for source in SOURCES {
            let mut moved = graph.clone();
            recoordinate(&mut moved, &centre, source);
            assert_eq!(
                sources(&graph, &centre, "x").contains(&source),
                moved.check().is_ok(),
                "{centre}.x over {source:?}: {:?}",
                moved.check()
            );
        }
        assert!(link_candidates(&graph, "aim1", "target").contains(&across));
        let offered = link_candidates(&graph, "aim1", "centre");
        assert!(!offered.contains(&across));
        for target in offered {
            let mut linked = graph.clone();
            link(&mut linked, "aim1", "centre", &target);
            assert!(
                linked.check().is_ok(),
                "centre from {target}: {:?}",
                linked.check()
            );
        }
    }

    #[test]
    fn mask_attaches_to_number_inputs_and_checks() {
        let mut graph = wash();
        assert!(accepts(&graph, "color1", "brightness", Kind::Mask));
        assert!(!accepts(&graph, "color1", "color", Kind::Mask));
        assert!(attach(&mut graph, "color1", "brightness", Kind::Mask).is_some());
        assert!(graph.check().is_ok(), "{:?}", graph.check());
    }

    #[test]
    fn a_linked_node_survives_one_unwire() {
        let mut graph = wash();
        promote(&mut graph, "color1", "brightness", Kind::Time);
        let curve = wired(&graph, "color1", "brightness");
        assert!(link_candidates(&graph, "color1", "alpha").contains(&curve));
        link(&mut graph, "color1", "alpha", &curve);
        set_input(&mut graph, "color1", "brightness", None);
        assert!(graph.nodes.contains_key(&curve));
        assert_eq!(
            references(&graph, &curve),
            [("color1".into(), "alpha".into())]
        );
    }

    #[test]
    fn a_link_never_makes_a_cycle() {
        let mut graph = wash();
        promote(&mut graph, "color1", "brightness", Kind::Random);
        let above = wired(&graph, "color1", "brightness");
        let random = wired(&graph, &above, "x");
        assert!(!link_candidates(&graph, &random, "contrast").contains(&above));
    }

    fn chase() -> ClipGraph {
        let mut graph = wash();
        promote(&mut graph, "color1", "brightness", Kind::Space);
        graph
    }

    #[test]
    fn columns_run_from_the_sources_to_the_output() {
        let mut graph = chase();
        multiply(&mut graph, "color1", "brightness");
        let product = wired(&graph, "color1", "brightness");
        promote(&mut graph, &product, "values", Kind::Time);
        let columns = columns(&graph);
        assert_eq!(columns[0], ["color1"]);
        let column = |id: &str| columns.iter().position(|c| c.iter().any(|n| n == id));
        for (id, node) in &graph.nodes {
            for (_, from) in node.wires() {
                assert!(column(from) > column(id), "{from} feeds {id}");
            }
        }
        assert_eq!(
            columns.iter().map(Vec::len).sum::<usize>(),
            graph.nodes.len()
        );
        let Some(Input::List(items)) = graph.nodes[&product].inputs.get("values") else {
            panic!("no items");
        };
        let wires: Vec<&str> = items.iter().filter_map(Input::source).collect();
        let at = &columns[column(wires[0]).unwrap()];
        let place = |id: &str| at.iter().position(|n| n == id);
        assert!(
            wires.windows(2).all(|pair| place(pair[0]) < place(pair[1])),
            "{columns:?}"
        );
        assert_eq!(columns, super::columns(&graph.clone()));
    }

    #[test]
    fn deleting_a_coordinate_takes_its_curve_and_gives_the_value_back() {
        let mut graph = chase();
        let curve = wired(&graph, "color1", "brightness");
        let space = wired(&graph, &curve, "x");
        delete(&mut graph, &space, |_, _, _| Some(Input::Number(0.5)));
        assert_eq!(graph.nodes.len(), 1);
        assert_eq!(
            graph.nodes["color1"].inputs.get("brightness"),
            Some(&Input::Number(0.5))
        );
        delete(&mut graph, "color1", |_, _, _| None);
        assert!(graph.nodes.contains_key("color1"), "the output stays");
    }

    #[test]
    fn attach_puts_a_curve_between_a_new_source_and_a_value() {
        let mut graph = wash();
        assert!(attach(&mut graph, "color1", "brightness", Kind::Shuffle).is_none());
        assert!(attach(&mut graph, "color1", "brightness", Kind::Random).is_some());
        assert!(graph.check().is_ok(), "{:?}", graph.check());
        let curve = wired(&graph, "color1", "brightness");
        let time = {
            let mut graph = wash();
            attach(&mut graph, "color1", "alpha", Kind::Curve);
            let curve = wired(&graph, "color1", "alpha");
            graph.nodes[&wired(&graph, &curve, "x")].kind
        };
        assert_eq!(time, Kind::Time);
        assert_eq!(graph.nodes[&wired(&graph, &curve, "x")].kind, Kind::Random);
    }

    #[test]
    fn multiply_builds_one_product_that_grows_and_gives_way_to_its_last_item() {
        let mut graph = wash();
        promote(&mut graph, "color1", "brightness", Kind::Time);
        let curve = wired(&graph, "color1", "brightness");
        multiply(&mut graph, "color1", "brightness");
        let product = wired(&graph, "color1", "brightness");
        assert_eq!(graph.nodes[&product].kind, Kind::Math);
        assert!(graph.check().is_ok(), "{:?}", graph.check());
        multiply(&mut graph, "color1", "brightness");
        assert_eq!(wired(&graph, "color1", "brightness"), product);
        let items = |graph: &ClipGraph| match graph.nodes[&product].inputs.get("values") {
            Some(Input::List(items)) => items.clone(),
            other => panic!("values: {other:?}"),
        };
        assert_eq!(items(&graph).len(), 3);
        promote(&mut graph, "color1", "alpha", Kind::Space);
        let other = wired(&graph, "color1", "alpha");
        assert!(link_candidates(&graph, &product, "values").contains(&other));
        link(&mut graph, &product, "values", &other);
        assert_eq!(items(&graph).len(), 4);
        assert!(!link_candidates(&graph, &product, "values").contains(&curve));
        delete(&mut graph, &other, |_, _, _| None);
        assert_eq!(items(&graph).len(), 3);
        remove_item(&mut graph, &product, "values", 2);
        remove_item(&mut graph, &product, "values", 1);
        assert!(!graph.nodes.contains_key(&product));
        assert_eq!(wired(&graph, "color1", "brightness"), curve);
        assert!(graph.check().is_ok(), "{:?}", graph.check());
    }

    #[test]
    fn a_plain_value_multiplies_with_a_one_and_a_lone_number_goes_back_to_the_input() {
        let mut graph = wash();
        set_input(&mut graph, "color1", "brightness", Some(Input::Number(0.5)));
        multiply(&mut graph, "color1", "brightness");
        assert!(graph.check().is_ok(), "{:?}", graph.check());
        let product = wired(&graph, "color1", "brightness");
        remove_item(&mut graph, &product, "values", 1);
        assert_eq!(
            graph.nodes["color1"].inputs.get("brightness"),
            Some(&Input::Number(0.5))
        );
        // A color holds no number, so a plain color has nothing to multiply.
        assert!(!can_multiply(&graph, "color1", "color"));
    }

    #[test]
    fn a_mirror_plane_sits_at_the_centre_when_empty() {
        let mut graph = wash();
        promote(&mut graph, "color1", "brightness", Kind::Space);
        let space = wired(&graph, &wired(&graph, "color1", "brightness"), "x");
        insert(&mut graph, &space, "points", Kind::Mirror);
        let mirror = wired(&graph, &space, "points");
        assert_eq!(shown(&graph, &mirror, "at"), Some(Input::Number(0.5)));
        assert_eq!(
            spec(&graph, &mirror, "at").and_then(|s| s.unit),
            Some(Unit::Share)
        );
    }

    #[test]
    fn a_shuffle_takes_a_new_time_with_events_every_beat() {
        let mut graph = wash();
        promote(&mut graph, "color1", "brightness", Kind::Space);
        let space = wired(&graph, &wired(&graph, "color1", "brightness"), "x");
        insert(&mut graph, &space, "points", Kind::Shuffle);
        let shuffle = wired(&graph, &space, "points");
        assert!(accepts(&graph, &shuffle, "time", Kind::Time));
        assert!(!accepts(&graph, &shuffle, "time", Kind::Random));
        insert(&mut graph, &shuffle, "time", Kind::Time);
        let time = wired(&graph, &shuffle, "time");
        assert_eq!(
            graph.nodes[&time].inputs.get("every"),
            Some(&Input::Number(1.))
        );
        assert!(graph.check().is_ok(), "{:?}", graph.check());
    }

    #[test]
    fn a_new_random_draws_anew_on_a_clock_of_its_own() {
        let mut graph = wash();
        promote(&mut graph, "color1", "brightness", Kind::Random);
        let random = wired(&graph, &wired(&graph, "color1", "brightness"), "x");
        let time = wired(&graph, &random, "time");
        assert!(graph.nodes[&time].inputs.contains_key("every"));
        assert!(graph.check().is_ok(), "{:?}", graph.check());
    }

    #[test]
    fn a_time_on_a_button_counts_its_presses_for_as_long_as_it_counted_beats() {
        let mut graph = wash();
        promote(&mut graph, "color1", "alpha", Kind::Time);
        let time = wired(&graph, &wired(&graph, "color1", "alpha"), "x");
        set_input(&mut graph, &time, "every", Some(Input::Number(2.)));
        assert!(accepts(&graph, &time, "on", Kind::Button));
        assert!(!accepts(&graph, &time, "on", Kind::Time));
        insert(&mut graph, &time, "on", Kind::Button);
        let node = &graph.nodes[&time];
        assert!(!node.inputs.contains_key("every"), "presses, not beats");
        assert_eq!(node.inputs.get("duration"), Some(&Input::Number(2.)));
        assert!(graph.check().is_ok(), "{:?}", graph.check());
        assert!(graph.pad().is_some(), "its button is the pad");
    }

    #[test]
    fn a_new_value_holds_what_the_input_held_and_gives_it_back_on_delete() {
        let mut graph = wash();
        set_input(&mut graph, "color1", "brightness", Some(Input::Number(0.4)));
        attach(&mut graph, "color1", "brightness", Kind::Value);
        let value = wired(&graph, "color1", "brightness");
        assert_eq!(graph.nodes[&value].kind, Kind::Value);
        assert_eq!(shown(&graph, &value, "value"), Some(Input::Number(0.4)));
        assert_eq!(
            spec(&graph, &value, "value").map(|s| (s.ty, s.unit)),
            Some((Ty::Number, Some(Unit::Share)))
        );
        assert!(graph.check().is_ok(), "{:?}", graph.check());
        assert!(link_candidates(&graph, "color1", "alpha").contains(&value));
        promote(&mut graph, "color1", "alpha", Kind::Time);
        let time = wired(&graph, &wired(&graph, "color1", "alpha"), "x");
        assert!(!link_candidates(&graph, &time, "delay").contains(&value));
        link(&mut graph, "color1", "alpha", &value);
        delete(&mut graph, &value, |_, _, _| None);
        for input in ["brightness", "alpha"] {
            assert_eq!(
                graph.nodes["color1"].inputs.get(input),
                Some(&Input::Number(0.4))
            );
        }
        attach(&mut graph, "color1", "color", Kind::Value);
        let value = wired(&graph, "color1", "color");
        assert_eq!(spec(&graph, &value, "value").map(|s| s.ty), Some(Ty::Color));
        assert_eq!(
            shown(&graph, &value, "value"),
            Some(Input::Color([1., 1., 1.]))
        );
        assert!(graph.check().is_ok(), "{:?}", graph.check());
    }

    #[test]
    fn a_turned_vector_keeps_its_length_and_rises() {
        let v = turned_up([0., 1., 0.], 30.);
        assert!((v[0].powi(2) + v[1].powi(2) + v[2].powi(2) - 1.).abs() < 1e-9);
        assert!(v[2] > 0.49 && v[2] < 0.51);
    }
}
