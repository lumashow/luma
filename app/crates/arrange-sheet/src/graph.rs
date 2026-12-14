use std::collections::BTreeMap;
use std::rc::Rc;

use luma_patterns as p;
use luma_ui::arg::color::{ColorArg, ColorArgEditor};
use luma_ui::arg::gradient::{Gradient, GradientStop, Light};
use luma_ui::arg::number::DraftedNumber;
use luma_ui::arg::random::{self, RandomPreview};
use luma_ui::arg::strip::{self, CurveStrip, StripValue};
use p::clip_graph::{definition, grid, ClipGraph, Input, Kind, Node};

use crate::edit::{self, Ty};
use crate::{sentence_case, Beats};

pub mod presets {
    use luma_patterns as p;
    use luma_ui::arg::strip::StripValue;

    pub fn curve(name: &str) -> Option<p::Envelope> {
        p::presets().curve(name).cloned()
    }

    pub fn curves() -> Vec<(String, StripValue)> {
        p::presets()
            .curves
            .iter()
            .map(|preset| {
                (
                    preset.name.clone(),
                    StripValue::Number(preset.curve.clone()),
                )
            })
            .collect()
    }

    pub fn curve_name(points: &p::Envelope) -> Option<String> {
        p::presets()
            .curves
            .iter()
            .find(|preset| preset.curve == *points)
            .map(|preset| preset.name.clone())
    }
}

pub(crate) const VECTOR_GAP: f32 = 8.;
/// A vector component shows at most this many decimals, so it fits its
/// third of the row.
pub(crate) const VECTOR_DECIMALS: usize = 3;
pub(crate) const VECTOR_FIELD_W: f32 = (crate::canvas::NODE_FIELD_W - 2. * VECTOR_GAP) / 3.;
pub(crate) const PLOT_H: f32 = 56.;

pub(crate) fn ui_gradient(gradient: &p::Gradient) -> Gradient {
    Gradient::new(gradient.stops.iter().map(|stop| GradientStop {
        t: stop.t as f32,
        color: Light {
            a: stop.alpha as f32,
            ..Light::opaque(stop.color)
        },
    }))
}

pub(crate) fn pattern_gradient(gradient: &Gradient) -> p::Gradient {
    let mut stops: Vec<_> = gradient
        .stops()
        .iter()
        .map(|stop| p::ColorStop {
            t: f64::from(stop.t).clamp(0., 1.),
            color: stop.color.channels().map(|v| v.clamp(0., 1.)),
            alpha: f64::from(stop.color.a).clamp(0., 1.),
        })
        .collect();
    stops.sort_by(|a, b| a.t.total_cmp(&b.t));
    p::Gradient { stops }
}

pub(crate) fn strip_scale(graph: &ClipGraph, curve: &str) -> ([f64; 2], Option<&'static str>) {
    let bound = |name: &str| {
        let held = graph.nodes.get(curve)?.inputs.get(name);
        match held
            .map(|held| graph.resolve(held).clone())
            .or_else(|| edit::shown(graph, curve, name))
        {
            Some(Input::Number(v)) => Some(v),
            _ => None,
        }
    };
    let unit = edit::spec(graph, curve, "low").and_then(|spec| spec.unit);
    match (bound("low"), bound("high")) {
        (Some(low), Some(high)) => {
            let scale = edit::scale(unit);
            ([low * scale, high * scale], edit::suffix(unit))
        }
        _ => ([0., 1.], None),
    }
}

pub(crate) fn coordinate(graph: &ClipGraph, curve: &str) -> Option<(String, Kind)> {
    let x = graph.nodes.get(curve)?.inputs.get("x")?.source()?;
    Some((x.to_owned(), graph.nodes.get(x)?.kind))
}

pub(crate) fn describe(graph: &ClipGraph, id: &str) -> String {
    let label = edit::label(graph, id);
    let Some(node) = graph.nodes.get(id) else {
        return label;
    };
    if node.kind == Kind::Math {
        return format!("{label} · {}", math_summary(graph, id));
    }
    if node.kind == Kind::Value {
        return match node.inputs.get("value") {
            Some(Input::Number(v)) => format!("{label} · {}", short(*v)),
            Some(Input::Vector(v) | Input::Color(v)) => {
                format!(
                    "{label} · ({}, {}, {})",
                    short(v[0]),
                    short(v[1]),
                    short(v[2])
                )
            }
            _ => label,
        };
    }
    if node.kind != Kind::Curve {
        return label;
    }
    let shape = match node.inputs.get("shape") {
        Some(Input::Points(points)) => presets::curve_name(points),
        None => Some("Ramp up".to_owned()),
        _ => None,
    };
    match shape.or_else(|| coordinate(graph, id).map(|(_, kind)| edit::source_label(kind).into())) {
        Some(detail) => format!("{label} · {detail}"),
        None => label,
    }
}

pub(crate) fn op_symbol(op: &str) -> &str {
    match op {
        "*" => "×",
        "-" => "−",
        other => other,
    }
}

fn short(value: f64) -> String {
    let text = format!("{value:.2}");
    let text = text.trim_end_matches('0').trim_end_matches('.');
    if text == "-0" { "0" } else { text }.to_owned()
}

fn item_text(graph: &ClipGraph, item: &Input) -> String {
    match item {
        Input::Number(v) => short(*v),
        Input::Wire(to) => edit::label(graph, to),
        _ => "…".into(),
    }
}

pub(crate) fn math_summary(graph: &ClipGraph, id: &str) -> String {
    let Some(node) = graph.nodes.get(id) else {
        return String::new();
    };
    let items: Vec<String> = node
        .inputs
        .get("values")
        .map(|values| match values {
            Input::List(items) => items.iter().map(|item| item_text(graph, item)).collect(),
            one => vec![item_text(graph, one)],
        })
        .unwrap_or_default();
    match node.setting("op").unwrap_or("*") {
        op @ ("*" | "+" | "-") => items.join(&format!(" {} ", op_symbol(op))),
        op => format!("{op}({})", items.join(", ")),
    }
}

pub(crate) fn curve_summary(graph: &ClipGraph, id: &str) -> String {
    let Some(node) = graph.nodes.get(id) else {
        return String::new();
    };
    let mut parts = Vec::new();
    if let Some((x, _)) = coordinate(graph, id) {
        parts.push(edit::label(graph, &x));
    }
    if node.setting("kind") == Some("color") {
        let name = match node.inputs.get("gradient") {
            Some(Input::Gradient(gradient)) => {
                let value = StripValue::Gradient(ui_gradient(gradient));
                strip::gradient_presets()
                    .into_iter()
                    .find(|(_, preset)| *preset == value)
                    .map_or("gradient".to_owned(), |(name, _)| name.to_string())
            }
            _ => "gradient".to_owned(),
        };
        parts.push(name);
        return parts.join(" · ");
    }
    let bound = |name: &str| match node.inputs.get(name) {
        Some(item @ (Input::Number(_) | Input::Wire(_))) => Some(item_text(graph, item)),
        Some(_) => None,
        None => edit::empty(graph, id, name)
            .as_ref()
            .map(|item| item_text(graph, item)),
    };
    if let (Some(low), Some(high)) = (bound("low"), bound("high")) {
        parts.push(format!("{low}→{high}"));
    }
    parts.join(" · ")
}

pub(crate) fn item_key(input: &str, index: usize) -> String {
    format!("{input}#{index}")
}

pub(crate) fn field_value(graph: &ClipGraph, id: &str, key: &str) -> Option<Input> {
    let Some((input, index)) = key.split_once('#') else {
        return edit::shown(graph, id, key);
    };
    let Input::List(items) = graph.nodes.get(id)?.inputs.get(input)? else {
        return None;
    };
    items
        .get(index.parse::<usize>().ok()?)
        .filter(|item| matches!(item, Input::Number(_)))
        .cloned()
}

pub(crate) fn grid_snap(
    graph: &ClipGraph,
    id: &str,
    input: &str,
) -> Option<Rc<dyn Fn(f64) -> f64>> {
    let kind = graph.nodes.get(id)?.kind;
    let input = input.to_owned();
    grid::on_grid(kind, &input)
        .then(|| Rc::new(move |beats| grid::snap(kind, &input, beats)) as Rc<dyn Fn(f64) -> f64>)
}

pub(crate) fn field_name(graph: &ClipGraph, id: &str, input: &str) -> String {
    format!(
        "{} {}",
        edit::label(graph, id),
        input_label(input).to_lowercase()
    )
}

/// Before the delay the playhead holds at 0 and after the event at 1, as
/// the curve holds its ends there.
pub(crate) fn clock_of(graph: &ClipGraph, beats: &Beats, curve: &str) -> Option<strip::Clock> {
    let Beats {
        length,
        elapsed,
        playing,
        ..
    } = *beats;
    let (time, _) = coordinate(graph, curve)?;
    let time = graph
        .nodes
        .get(&time)
        .filter(|time| !time.inputs.contains_key("on"))?;
    let number = |name: &str| match time.inputs.get(name).map(|held| graph.resolve(held)) {
        Some(Input::Number(v)) => Some(Some(*v)),
        None => Some(None),
        _ => None,
    };
    let every = number("every")?.filter(|every| *every > 0.);
    let duration = number("duration")?.filter(|duration| *duration > 0.);
    let (delay, phase) = (number("delay")?.unwrap_or(0.), number("phase")?);
    let life = duration.or(every).unwrap_or(length);
    if life <= 0. {
        return None;
    }
    let age = every.map_or(elapsed, |every| elapsed.rem_euclid(every));
    let inside = (0. ..=length).contains(&elapsed) && age <= life;
    let x = (age / life).clamp(0., 1.) - delay / life;
    let x = match phase {
        // Degrees: 360 is one event.
        Some(phase) if phase != 0. => (x + phase / 360.).rem_euclid(1.),
        _ => x.clamp(0., 1.),
    };
    Some(strip::Clock {
        beats: life,
        phase: inside.then_some(x),
        playing,
    })
}

/// One place per head, outside 0–1 where a head is past an end of the curve.
pub(crate) fn heads_of(
    graph: &ClipGraph,
    seed: u64,
    beats: &Beats,
    cells: &[p::Cell],
    curve: &str,
) -> Option<Rc<[f64]>> {
    let (space, _) = coordinate(graph, curve)?;
    let Beats {
        start,
        length,
        elapsed,
        ..
    } = *beats;
    let places = graph
        .coordinate_at_heads(
            &space,
            p::Frame {
                cells,
                features: None,
                beat: start + elapsed.clamp(0., length.next_down().max(0.)),
                clip_start: start,
                clip_duration: length,
                seed,
            },
        )
        .ok()?;
    Some(places.into_iter().flatten().collect())
}

pub(crate) fn random_settings(graph: &ClipGraph, node: &Node) -> random::Settings {
    let mut held = Vec::new();
    let clock = node
        .inputs
        .get("time")
        .and_then(Input::source)
        .and_then(|time| graph.nodes.get(time));
    let every = match clock {
        Some(time) if time.inputs.contains_key("on") => {
            held.push("a draw per press every 4 beats".to_owned());
            Some(4.)
        }
        Some(time) => match time.inputs.get("every").map(|every| graph.resolve(every)) {
            Some(Input::Number(every)) => Some(*every),
            Some(_) => {
                held.push("every at 4 beats".to_owned());
                Some(4.)
            }
            None => None,
        },
        None => None,
    };
    let mut number = |input: &str, empty: f64, note: &str| match node
        .inputs
        .get(input)
        .map(|input| graph.resolve(input))
    {
        Some(Input::Number(v)) => Some(*v),
        Some(_) => {
            held.push(note.to_owned());
            Some(empty)
        }
        None => None,
    };
    let glide = number("glide", 0., "glide at 0").unwrap_or(0.);
    let scale = number("scale", 0.25, "scale at 25 %");
    let contrast = number("contrast", 0., "contrast at 0").unwrap_or(0.);
    random::Settings {
        every,
        glide,
        scale,
        contrast,
        held,
    }
}

pub(crate) fn menu_key(id: &str, input: &str) -> usize {
    format!("{id}.{input}")
        .bytes()
        .fold(0xcbf29ce484222325usize, |h, b| {
            (h ^ usize::from(b)).wrapping_mul(0x100000001b3)
        })
}

pub(crate) struct Chip {
    pub reading: String,
    pub options: Vec<(String, Pick)>,
}

#[derive(Clone, Debug)]
pub(crate) enum Pick {
    Value,
    Empty,
    Promote(Kind),
    Insert(Kind),
    Coordinate(Kind),
    Multiply,
}

pub(crate) fn chip(graph: &ClipGraph, id: &str, input: &str) -> Option<Chip> {
    let spec = edit::spec(graph, id, input)?;
    if definition(graph.nodes.get(id)?.kind)
        .input(input)
        .is_some_and(|def| def.fixed)
    {
        return None;
    }
    let held = graph.nodes.get(id)?.inputs.get(input);
    let wired = held.and_then(Input::source).and_then(|to| {
        let node = graph.nodes.get(to)?;
        Some((to.to_owned(), node.kind))
    });
    let mut options: Vec<(String, Pick)> = Vec::new();
    let reading = match spec.ty {
        Ty::Number | Ty::Vector | Ty::Color => {
            let showable = edit::empty(graph, id, input).is_some();
            options.push(("Value".into(), Pick::Value));
            if !showable
                && edit::first_value(graph, id, input).is_some()
                && !is_bound(graph, id, input)
            {
                options.push((
                    edit::empty_note(&graph.nodes[id], input).into(),
                    Pick::Empty,
                ));
            }
            options.extend(
                edit::sources(graph, id, input)
                    .into_iter()
                    .map(|kind| (edit::source_label(kind).into(), Pick::Promote(kind))),
            );
            if edit::can_multiply(graph, id, input) {
                options.push((Kind::Math.label().into(), Pick::Multiply));
            }
            match (&wired, held) {
                (Some((to, _)), _) => from_name(graph, to),
                (None, None) if !showable => edit::empty_note(&graph.nodes[id], input).into(),
                _ => "Value".into(),
            }
        }
        Ty::Coordinate => {
            options.extend(
                edit::sources(graph, id, input)
                    .into_iter()
                    .map(|kind| (edit::source_label(kind).into(), Pick::Coordinate(kind))),
            );
            wired.map_or("None".into(), |(to, _)| from_name(graph, &to))
        }
        Ty::Points => {
            options.push(("All".into(), Pick::Empty));
            options.extend(
                edit::SHAPERS
                    .iter()
                    .map(|kind| (kind.label().into(), Pick::Insert(*kind))),
            );
            wired.map_or("All".into(), |(to, _)| from_name(graph, &to))
        }
        Ty::Time => {
            options.push(("Once".into(), Pick::Empty));
            options.push((Kind::Time.label().into(), Pick::Insert(Kind::Time)));
            wired.map_or("Once".into(), |(to, _)| from_name(graph, &to))
        }
        Ty::Button => {
            options.push(("None".into(), Pick::Empty));
            options.push((Kind::Button.label().into(), Pick::Insert(Kind::Button)));
            wired.map_or("None".into(), |(to, _)| from_name(graph, &to))
        }
        Ty::Shape | Ty::Gradient | Ty::Values => return None,
    };
    Some(Chip { reading, options })
}

pub(crate) fn from_name(graph: &ClipGraph, to: &str) -> String {
    format!("← {}", edit::label(graph, to))
}

/// A curve's low or high has no empty to go back to when the curve is a
/// vector.
fn is_bound(graph: &ClipGraph, id: &str, input: &str) -> bool {
    graph
        .nodes
        .get(id)
        .is_some_and(|node| node.kind == Kind::Curve)
        && matches!(input, "low" | "high")
}

pub(crate) fn restore(
    graph: &ClipGraph,
    id: &str,
    input: &str,
    last: Option<&Input>,
) -> Option<Input> {
    last.cloned().or_else(|| {
        edit::empty(graph, id, input)
            .is_none()
            .then(|| edit::first_value(graph, id, input))
            .flatten()
    })
}

pub(crate) fn input_label(input: &str) -> String {
    let words = match input {
        "low_hz" => "low",
        "high_hz" => "high",
        other => other,
    };
    sentence_case(&words.replace('_', " "))
}

pub(crate) fn port_name(input: &str) -> String {
    match input.split_once('#') {
        Some((list, index)) => {
            let place = index.parse::<usize>().map_or(0, |index| index + 1);
            format!("{} {place}", input_label(list).to_lowercase())
        }
        None => input_label(input).to_lowercase(),
    }
}

pub(crate) fn links(graph: &ClipGraph) -> Vec<(String, (String, String))> {
    let mut links = Vec::new();
    for (id, node) in &graph.nodes {
        for (input, held) in &node.inputs {
            match held {
                Input::List(items) => {
                    for (index, item) in items.iter().enumerate() {
                        if let Some(from) = item.source() {
                            links.push((from.to_owned(), (id.clone(), item_key(input, index))));
                        }
                    }
                }
                one => {
                    if let Some(from) = one.source() {
                        links.push((from.to_owned(), (id.clone(), input.clone())));
                    }
                }
            }
        }
    }
    links
}

pub(crate) fn visible(node: &Node, input: &str) -> bool {
    match (node.kind, input) {
        (Kind::Aim, "direction") => node.setting("base") == Some("direction"),
        (Kind::Aim, "target") => node.setting("base") != Some("direction"),
        (Kind::Space, "centre") => {
            matches!(node.setting("kind"), Some("radial" | "angle"))
        }
        (Kind::Space, "every") => node.setting("kind") == Some("order"),
        (Kind::Curve, "low" | "high") => node.setting("kind") != Some("color"),
        (Kind::Curve, "gradient") => node.setting("kind") == Some("color"),
        _ => true,
    }
}

pub(crate) fn curve_value(graph: &ClipGraph, id: &str) -> StripValue {
    let color = graph.nodes[id].setting("kind") == Some("color");
    match (
        edit::shown(graph, id, "gradient"),
        edit::shown(graph, id, "shape"),
    ) {
        (Some(Input::Gradient(gradient)), _) if color => {
            StripValue::Gradient(ui_gradient(&gradient))
        }
        (_, Some(Input::Points(points))) => StripValue::Number(points),
        _ => StripValue::Number(edit::preset_curve("Ramp up")),
    }
}

pub(crate) struct Controls {
    synced: ClipGraph,
    pub fields: BTreeMap<(String, String), Field>,
    pub random: BTreeMap<String, RandomPreview>,
}

/// What a field's view reads when its control is gone: an edit can rebuild
/// the controls inside the event that the field's widget is still handling.
pub(crate) struct Spares {
    pub number: DraftedNumber,
    pub color: ColorArgEditor,
    pub strip: CurveStrip,
    pub name: luma_ui::text_input::TextInput,
}

impl Default for Spares {
    fn default() -> Self {
        Self {
            number: DraftedNumber::new("spare", 0., 0., 1., 0.),
            color: ColorArgEditor::new("spare", color_arg([1., 1., 1.])),
            strip: CurveStrip::new(
                "spare",
                StripValue::Number(p::Envelope::linear(vec![[0., 0.], [1., 1.]])),
            ),
            name: luma_ui::text_input::TextInput::search(""),
        }
    }
}

pub(crate) enum Field {
    Number(DraftedNumber),
    /// U, V and Z.
    Vector(Box<[DraftedNumber; 3]>),
    Color(ColorArgEditor),
    Strip(CurveStrip),
}

fn color_arg(rgb: [f64; 3]) -> ColorArg {
    ColorArg::decode(rgb.map(|c| c as f32), 1.)
}

fn number_field(
    name: String,
    value: f64,
    spec: edit::Spec,
    width: f32,
    decimals: usize,
    snap: Option<Rc<dyn Fn(f64) -> f64>>,
) -> DraftedNumber {
    let scale = edit::scale(spec.unit);
    let [low, high] = spec.range.map(|v| v * scale);
    let field = DraftedNumber::new(
        name,
        value * scale,
        low.min(value * scale),
        high.max(value * scale),
        width,
    )
    .with_decimals(decimals);
    let field = match snap {
        Some(snap) => field.with_snap(move |v| snap(v)),
        None => field,
    };
    match edit::suffix(spec.unit) {
        Some(unit) => field.with_unit(unit),
        None => field,
    }
}

/// The field leaves room for the item's remove button.
fn item_field(graph: &ClipGraph, id: &str, input: &str, index: usize) -> Option<Field> {
    let spec = edit::spec(graph, id, input)?;
    let Some(Input::Number(value)) = field_value(graph, id, &item_key(input, index)) else {
        return None;
    };
    Some(Field::Number(number_field(
        format!("{}: item {}", field_name(graph, id, input), index + 1),
        value,
        spec,
        crate::canvas::NODE_FIELD_W - luma_ui::CONTROL_HEIGHT - VECTOR_GAP,
        luma_ui::arg::number::DECIMALS,
        None,
    )))
}

fn field(graph: &ClipGraph, id: &str, input: &str, value: &Input) -> Option<Field> {
    let spec = edit::spec(graph, id, input)?;
    Some(match (spec.ty, value) {
        (Ty::Number, Input::Number(v)) => Field::Number(number_field(
            field_name(graph, id, input),
            *v,
            spec,
            crate::canvas::NODE_FIELD_W,
            luma_ui::arg::number::DECIMALS,
            grid_snap(graph, id, input),
        )),
        (Ty::Vector, Input::Vector(v)) => {
            let spec = edit::Spec {
                ty: Ty::Number,
                ..spec
            };
            Field::Vector(Box::new([0, 1, 2].map(|axis| {
                number_field(
                    format!(
                        "{}: {}",
                        field_name(graph, id, input),
                        ["u", "v", "z"][axis]
                    ),
                    v[axis],
                    spec,
                    VECTOR_FIELD_W,
                    VECTOR_DECIMALS,
                    None,
                )
            })))
        }
        (Ty::Color, Input::Color(rgb)) => Field::Color(
            ColorArgEditor::new(field_name(graph, id, input), color_arg(*rgb)).rgb_only(),
        ),
        (Ty::Shape, Input::Points(points)) => {
            let (range, unit) = strip_scale(graph, id);
            Field::Strip(
                CurveStrip::new(edit::label(graph, id), StripValue::Number(points.clone()))
                    .with_presets(presets::curves())
                    .with_scale(range, unit),
            )
        }
        (Ty::Gradient, Input::Gradient(gradient)) => Field::Strip(
            CurveStrip::new(
                format!("{} colors", edit::label(graph, id)),
                StripValue::Gradient(ui_gradient(gradient)),
            )
            .with_presets(strip::gradient_presets()),
        ),
        _ => return None,
    })
}

pub(crate) fn build(graph: &ClipGraph) -> Controls {
    let mut fields = BTreeMap::new();
    for (id, node) in &graph.nodes {
        for (input, _) in &definition(node.kind).inputs {
            if let Some(Input::List(items)) = node.inputs.get(*input) {
                for index in 0..items.len() {
                    if let Some(field) = item_field(graph, id, input, index) {
                        fields.insert((id.clone(), item_key(input, index)), field);
                    }
                }
                continue;
            }
            let Some(value) = edit::shown(graph, id, input) else {
                continue;
            };
            if let Some(field) = field(graph, id, input, &value) {
                fields.insert((id.clone(), (*input).to_owned()), field);
            }
        }
    }
    let random = graph
        .nodes
        .iter()
        .filter(|(_, node)| node.kind == Kind::Random)
        .map(|(id, node)| (id.clone(), random_preview(graph, id, node)))
        .collect();
    Controls {
        synced: graph.clone(),
        fields,
        random,
    }
}

/// The shape is the same as when they were built.
pub(crate) fn sync(controls: &mut Controls, graph: &ClipGraph) {
    if controls.synced == *graph {
        return;
    }
    for ((id, key), field) in &mut controls.fields {
        let before = field_value(&controls.synced, id, key);
        let now = field_value(graph, id, key);
        let rescaled = matches!(field, Field::Strip(_))
            && strip_scale(&controls.synced, id) != strip_scale(graph, id);
        if before == now && !rescaled {
            continue;
        }
        let input = key.split('#').next().unwrap_or(key);
        let scale = edit::spec(graph, id, input).map_or(1., |spec| edit::scale(spec.unit));
        match (field, now) {
            (Field::Number(field), Some(Input::Number(v))) => field.set_value(v * scale),
            (Field::Vector(fields), Some(Input::Vector(v))) => {
                for (field, value) in fields.iter_mut().zip(v) {
                    field.set_value(value * scale);
                }
            }
            (Field::Color(field), Some(Input::Color(rgb))) => field.set_value(color_arg(rgb)),
            (Field::Strip(strip), Some(Input::Points(points))) => {
                let (range, unit) = strip_scale(graph, id);
                strip.set_scale(range, unit);
                strip.set_value(StripValue::Number(points));
            }
            (Field::Strip(strip), Some(Input::Gradient(gradient))) => {
                strip.set_value(StripValue::Gradient(ui_gradient(&gradient)));
            }
            _ => {}
        }
    }
    for (id, preview) in &mut controls.random {
        if let Some(node) = graph.nodes.get(id) {
            preview.set_value(random_settings(graph, node));
        }
    }
    controls.synced = graph.clone();
}

fn random_preview(graph: &ClipGraph, id: &str, node: &Node) -> RandomPreview {
    let at = id.to_owned();
    let sampler: random::Sampler = Rc::new(move |settings, seed, place, beats| {
        p::clip_graph::sample_random(
            &at,
            seed,
            place,
            beats,
            settings.every,
            settings.glide,
            settings.scale,
            settings.contrast,
        )
        .ok()
    });
    let mut preview = RandomPreview::new(edit::label(graph, id), sampler);
    preview.set_value(random_settings(graph, node));
    preview
}
