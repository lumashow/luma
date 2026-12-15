//! The one type checker. Score writes, the UI and Python
//! all run it.
use super::{definition, ClipGraph, InputDef, InputType, Kind, Node, Produces, Unit, VERSION};
use super::{grid, Input, MAX_NODES};
use crate::{BlendMode, Clip, Error, Result};
use std::collections::{BTreeSet, HashMap};

/// Rules 1–5, in order: graph, node, value, wire, axes.
pub fn check(graph: &ClipGraph) -> Result<()> {
    structure(graph)?;
    let ids = graph.ids_in_order();
    for id in &ids {
        node_shape(id, &graph.nodes[*id])?;
    }
    for id in &ids {
        if graph.nodes[*id].kind == Kind::Value {
            value_node(graph, id)?;
        }
    }
    for id in &ids {
        values(graph, id, &graph.nodes[*id])?;
    }
    for id in &ids {
        wires(graph, id, &graph.nodes[*id])?;
    }
    for id in &ids {
        if matches!(graph.nodes[*id].kind, Kind::Curve | Kind::Mask | Kind::Math) {
            curve_destinations(graph, id)?;
        }
    }
    let mut memo = HashMap::new();
    for id in &ids {
        axes(graph, id, &mut memo)?;
    }
    graph.check_controls()
}

/// [`check`] and then rule 6: the clip's name, blend mode and time range.
pub fn check_clip(clip: &Clip) -> Result<()> {
    check(&clip.graph)?;
    let name = clip.name.trim();
    if name.is_empty() {
        return fail(r#"clip: expected a name; got none. Example: name="Kick chase""#);
    }
    let length = clip.name.chars().count();
    if length > 64 {
        return fail(format!(
            r#"clip: expected a name of at most 64 characters; got {length}. Example: name="Kick chase""#
        ));
    }
    if let Some(kind) = clip.graph.output_kind() {
        let modes = blend_modes(kind);
        if !modes.contains(&clip.blend_mode) {
            let names: Vec<&str> = modes.iter().map(|mode| mode.name()).collect();
            return fail(format!(
                r#"clip: expected a blend mode for {}: {}; got {}. Example: blend="replace""#,
                kind.name(),
                either(&names),
                clip.blend_mode.name()
            ));
        }
    }
    let (start, duration) = (clip.start, clip.duration);
    if !start.is_finite()
        || !duration.is_finite()
        || duration <= 0.
        || !(start + duration).is_finite()
    {
        return fail(format!(
            "clip: expected a finite start and a duration above 0; got start {start} and duration {duration}. Example: at=(\"9\", \"11\")"
        ));
    }
    Ok(())
}

/// The blend modes an output kind takes: aim blends by `replace` or
/// `offset`; laser by `replace`, which morphs the beams under it into its
/// own, or `add`, which draws both; color and strobe by the light set.
pub fn blend_modes(kind: Kind) -> &'static [BlendMode] {
    match kind {
        Kind::Aim => &[BlendMode::Replace, BlendMode::Offset],
        Kind::Laser => &[BlendMode::Replace, BlendMode::Add],
        _ => &BlendMode::LIGHT,
    }
}

fn fail<T>(message: impl Into<String>) -> Result<T> {
    Err(Error(message.into()))
}

fn structure(graph: &ClipGraph) -> Result<()> {
    if graph.version != VERSION {
        return fail(format!(
            r#"graph: expected version {VERSION}; got {}. Example: "version": {VERSION}"#,
            graph.version
        ));
    }
    let count = graph.nodes.len();
    if count == 0 || count > MAX_NODES {
        return fail(format!(
            "graph: expected 1–{MAX_NODES} nodes; got {count}. Example: color()"
        ));
    }
    let ids = graph.ids_in_order();
    if let Some(id) = ids.iter().find(|id| !is_name(id)) {
        return fail(format!(
            r#"graph: expected node ids that are Python names of at most {MAX_ID} letters, digits and _, such as cut or curve2; got "{id}". Example: cut"#
        ));
    }
    if let Some(id) = ids.iter().find(|id| is_reserved(id)) {
        return fail(format!(
            r#"graph: expected node ids that are not a builder name or a Python keyword; got "{id}". Example: {id}_1"#
        ));
    }
    let outputs: Vec<&str> = ids
        .iter()
        .copied()
        .filter(|id| graph.nodes[*id].kind.is_output())
        .collect();
    match outputs.len() {
        1 => {}
        0 => return fail("graph: expected one output node; got none. Example: color()"),
        _ => {
            return fail(format!(
                "graph: expected one output node; got {}. Example: one clip per output",
                list(&outputs)
            ))
        }
    }
    for id in &ids {
        let node = &graph.nodes[*id];
        for (input, source) in node.wires() {
            if !graph.nodes.contains_key(source) {
                return fail(format!(
                    "{id}.{input}: expected a wire to a node in this graph; got a wire to {source}. Example: {}",
                    example(node.kind, input)
                ));
            }
        }
    }
    if let Some(cycle) = find_cycle(graph, &ids) {
        return fail(format!(
            "graph: expected no loop; got {}. Example: wire each node only into nodes after it",
            cycle.join(" → ")
        ));
    }
    let mut feeds = BTreeSet::from([outputs[0]]);
    let mut pending = vec![outputs[0]];
    while let Some(id) = pending.pop() {
        for (_, source) in graph.nodes[id].wires() {
            if feeds.insert(source) {
                pending.push(source);
            }
        }
    }
    if let Some(id) = ids.iter().find(|id| !feeds.contains(**id)) {
        return fail(format!(
            "{id}: expected a wire into the output through other nodes; nothing reads it. Example: wire it into an input, or delete it"
        ));
    }
    Ok(())
}

pub const MAX_ID: usize = 32;

/// Names a node id may not take: the Python builders, whose bare names a
/// cell binds, and Python's keywords. `source()` assigns each node to a
/// variable of its id. Every kind has a builder of its name except `math`,
/// which is Python's operators; its name stays reserved all the same.
pub fn is_reserved(id: &str) -> bool {
    const OTHER_BUILDERS: &[&str] = &["preset", "max", "min"];
    const KEYWORDS: &[&str] = &[
        "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class",
        "continue", "def", "del", "elif", "else", "except", "finally", "for", "from", "global",
        "if", "import", "in", "is", "lambda", "nonlocal", "not", "or", "pass", "raise", "return",
        "try", "while", "with", "yield",
    ];
    Kind::from_name(id).is_some() || OTHER_BUILDERS.contains(&id) || KEYWORDS.contains(&id)
}

fn is_name(id: &str) -> bool {
    let mut chars = id.chars();
    id.len() <= MAX_ID
        && chars
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn find_cycle(graph: &ClipGraph, ids: &[&str]) -> Option<Vec<String>> {
    #[derive(Clone, Copy, PartialEq)]
    enum Mark {
        Open,
        Done,
    }
    fn visit<'a>(
        graph: &'a ClipGraph,
        id: &'a str,
        marks: &mut HashMap<&'a str, Mark>,
        path: &mut Vec<&'a str>,
    ) -> Option<Vec<String>> {
        match marks.get(id) {
            Some(Mark::Done) => return None,
            Some(Mark::Open) => {
                let start = path.iter().position(|seen| *seen == id)?;
                let mut cycle: Vec<String> = path[start..].iter().map(|s| s.to_string()).collect();
                cycle.push(id.to_string());
                return Some(cycle);
            }
            None => {}
        }
        marks.insert(id, Mark::Open);
        path.push(id);
        for (_, source) in graph.nodes[id].wires() {
            if let Some(cycle) = visit(graph, source, marks, path) {
                return Some(cycle);
            }
        }
        path.pop();
        marks.insert(id, Mark::Done);
        None
    }
    let mut marks = HashMap::new();
    ids.iter()
        .find_map(|id| visit(graph, id, &mut marks, &mut Vec::new()))
}

fn node_shape(id: &str, node: &Node) -> Result<()> {
    if let Some([x, y]) = node.at.filter(|at| !at.iter().all(|c| c.is_finite())) {
        return fail(format!(
            r#"{id}.at: expected a place on the canvas of two finite numbers; got [{x}, {y}]. Example: "at": [120, 80]"#
        ));
    }
    let definition = definition(node.kind);
    let kind = node.kind.name();
    for name in node.inputs.keys() {
        if definition.input(name).is_none() {
            let names: Vec<&str> = definition.inputs.iter().map(|(name, _)| *name).collect();
            let (first, _) = definition.inputs[0];
            return fail(format!(
                "{id}.{name}: expected an input of {kind}: {}; got {name}. Example: {}",
                list(&names),
                example(node.kind, first)
            ));
        }
    }
    for (name, value) in &node.settings {
        let Some(setting) = definition.setting(name) else {
            if definition.settings.is_empty() {
                return fail(format!(
                    "{id}.{name}: expected no settings on {kind}; got {name}. Example: {kind}()"
                ));
            }
            let names: Vec<&str> = definition.settings.iter().map(|(name, _)| *name).collect();
            return fail(format!(
                "{id}.{name}: expected a setting of {kind}: {}; got {name}. Example: {}=\"{}\"",
                list(&names),
                definition.settings[0].0,
                definition.settings[0].1.default
            ));
        };
        if !setting.options.is_empty() && !setting.options.contains(&value.as_str()) {
            return fail(format!(
                "{id}.{name}: expected {}; got \"{value}\". Example: {name}=\"{}\"",
                either(setting.options),
                setting.default
            ));
        }
    }
    if node.kind.is_live() {
        let name = node.setting("name").unwrap_or_default();
        if !is_control_name(name) {
            return fail(format!(
                "{id}.name: expected a control name in snake_case, such as drop or front_level; got \"{name}\". Example: name=\"{}\"",
                definition.setting("name").map_or("fader", |name| name.default)
            ));
        }
    }
    if node.kind == Kind::Button {
        for length in ["attack", "decay", "release", "sustain"] {
            let value = node.setting(length).unwrap_or_default();
            let most = if length == "sustain" { 1. } else { f64::MAX };
            if !value
                .parse::<f64>()
                .is_ok_and(|value| (0. ..=most).contains(&value))
            {
                let expected = if length == "sustain" {
                    "a level 0–1"
                } else {
                    "a length of 0 or more, in the button's unit"
                };
                return fail(format!(
                    "{id}.{length}: expected {expected}; got \"{value}\". Example: {length}=\"{}\"",
                    definition
                        .setting(length)
                        .map_or("0", |setting| setting.default)
                ));
            }
        }
    }
    Ok(())
}

pub fn is_control_name(name: &str) -> bool {
    let mut chars = name.chars();
    name.len() <= 64
        && chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

fn value_node(graph: &ClipGraph, id: &str) -> Result<()> {
    let asked = graph.asked(id);
    let mut kinds: Vec<&str> = Vec::new();
    for (_, _, kind) in &asked {
        if !kinds.contains(kind) {
            kinds.push(kind);
        }
    }
    let held = graph.nodes[id].inputs.get("value");
    let literal = held.map_or_else(|| "0.5".to_string(), python_value);
    if kinds.len() > 1 {
        let named: Vec<String> = asked
            .iter()
            .map(|(to, input, kind)| format!("{to}.{input} ({kind})"))
            .collect();
        let examples: Vec<String> = kinds
            .iter()
            .enumerate()
            .map(|(n, kind)| {
                let name = if n == 0 {
                    id.to_string()
                } else {
                    format!("{id}_{}", n + 1)
                };
                let value = match *kind {
                    "number" => "0.5",
                    "color" => "(1, 1, 1)",
                    _ => "(1, 0, 0)",
                };
                format!("{name} = value({value})")
            })
            .collect();
        return fail(format!(
            "{id}: expected one type; it feeds {}. Example: one value per type, such as {}",
            list(&named),
            list(&examples)
        ));
    }
    let mut dests = Vec::new();
    destinations(graph, id, false, &mut dests, 0);
    let mut units: Vec<Option<Unit>> = Vec::new();
    for dest in &dests {
        if !units.contains(&dest.def.unit) {
            units.push(dest.def.unit);
        }
    }
    if units.len() > 1 {
        let named: Vec<String> = dests
            .iter()
            .map(|dest| {
                format!(
                    "{} ({})",
                    dest.name(),
                    dest.def.unit.map_or("no unit", Unit::name)
                )
            })
            .collect();
        return fail(format!(
            "{id}: expected one unit; it feeds {}. Example: one value per unit, such as {id} = value({literal}) and {id}_2 = value({literal})",
            list(&named)
        ));
    }
    let (Some(kind), Some(held)) = (kinds.first(), held) else {
        return Ok(());
    };
    let (to, input, _) = asked[0];
    let fits = match held {
        Input::Number(_) => *kind == "number",
        Input::Vector(_) | Input::Color(_) => *kind != "number",
        _ => true,
    };
    if !fits {
        let (wanted, example) = match *kind {
            "number" => ("a number", "0.5"),
            "color" => ("a color (r, g, b)", "(1, 1, 1)"),
            _ => ("a vector (u, v, z)", "(1, 0, 0)"),
        };
        return fail(format!(
            "{id}.value: expected {wanted} because {id} feeds {to}.{input}; got {literal}. Example: {id} = value({example})"
        ));
    }
    Ok(())
}

fn python_value(input: &Input) -> String {
    match input {
        Input::Number(value) => format!("{value}"),
        Input::Vector(v) | Input::Color(v) => format!("({}, {}, {})", v[0], v[1], v[2]),
        _ => "0.5".into(),
    }
}

fn values(graph: &ClipGraph, id: &str, node: &Node) -> Result<()> {
    let definition = definition(node.kind);
    for (name, def) in &definition.inputs {
        let input = node.inputs.get(*name);
        let required = matches!(
            (node.kind, *name),
            (Kind::Curve, "x")
                | (Kind::Mask, "x")
                | (Kind::Math, "values")
                | (Kind::Value, "value")
        );
        let Some(input) = input else {
            if required {
                let expected = if def.ty == InputType::Number {
                    range_phrase(def)
                } else {
                    accepts(def)
                };
                return fail(format!(
                    "{id}.{name}: expected {expected}; got nothing. Example: {}",
                    example(node.kind, name)
                ));
            }
            continue;
        };
        let from_value = input
            .source()
            .filter(|source| {
                graph
                    .nodes
                    .get(*source)
                    .is_some_and(|n| n.kind == Kind::Value)
            })
            .filter(|_| {
                matches!(
                    def.ty,
                    InputType::Number | InputType::Vector | InputType::Color
                )
            });
        let Some(source) = from_value else {
            value_input(graph, id, node, name, def, input)?;
            beat_grid(id, node, name, input)?;
            continue;
        };
        let held = match (def.ty, graph.resolve(input)) {
            (InputType::Color, Input::Vector(v)) => Input::Color(*v),
            (InputType::Vector, Input::Color(v)) => Input::Vector(*v),
            (_, held) => held.clone(),
        };
        value_input(graph, id, node, name, def, &held).map_err(|Error(message)| {
            Error(message.replacen("; got ", &format!("; got {source} = "), 1))
        })?;
    }
    if node.kind == Kind::Time {
        press_clock(id, node)?;
    }
    if node.kind == Kind::Audio {
        let hz = |name: &str, empty: f64| match node.inputs.get(name) {
            None => Some(empty),
            Some(Input::Number(hz)) => Some(*hz),
            _ => None,
        };
        let (empty_low, empty_high) = crate::presets::empty_band();
        if let (Some(low), Some(high)) = (hz("low_hz", empty_low), hz("high_hz", empty_high)) {
            if high <= low {
                return fail(format!(
                    "{id}.high_hz: expected Hz above low_hz ({low}); got {high}. Example: high_hz={}",
                    (low * 2.).min(20000.)
                ));
            }
        }
    }
    Ok(())
}

/// Rule 3: a press clock (a time node `on` a button) counts presses, not
/// beats, so it takes no `every`; with no duration each press lasts until
/// the next and never ages, so it takes no delay or phase either.
fn press_clock(id: &str, node: &Node) -> Result<()> {
    if !node.inputs.contains_key("on") {
        return Ok(());
    }
    if node.inputs.contains_key("every") {
        return fail(format!(
            "{id}.every: expected no every on a clock that counts presses; got every and on. Example: time(on=button(\"hit\"), duration=1), or time(every=1)"
        ));
    }
    if node.inputs.contains_key("duration") {
        return Ok(());
    }
    if let Some(name) = ["delay", "phase"]
        .into_iter()
        .find(|name| node.inputs.contains_key(*name))
    {
        return fail(format!(
            "{id}.{name}: expected no {name} on a press that lasts until the next press, which does not age; got {name}. Example: duration=1, so each press lasts a beat"
        ));
    }
    Ok(())
}

fn beat_grid(id: &str, node: &Node, name: &str, input: &Input) -> Result<()> {
    match input {
        Input::Number(value) if !grid::is_on_grid(node.kind, name, *value) => fail(format!(
            "{id}.{name}: expected a beat on the grid (a multiple of 1/32 or 1/24); got {value}. Example: {name}={}",
            grid::fraction(grid::snap(node.kind, name, *value))
        )),
        _ => Ok(()),
    }
}

fn value_input(
    graph: &ClipGraph,
    id: &str,
    node: &Node,
    name: &str,
    def: &InputDef,
    input: &Input,
) -> Result<()> {
    let wrong_type = || {
        fail(format!(
            "{id}.{name}: expected {}; got {}. Example: {}",
            accepts(def),
            describe(graph, Some(input)),
            example(node.kind, name)
        ))
    };
    match (def.ty, input) {
        (InputType::Values, Input::List(items)) => math_values(id, node, items)?,
        (InputType::Values, _) => return wrong_type(),
        (InputType::Constant, Input::Number(value)) if value.is_finite() => {}
        (InputType::Constant, Input::Vector(value) | Input::Color(value))
            if value.iter().all(|v| v.is_finite()) => {}
        (InputType::Constant, _) => return wrong_type(),
        (_, Input::Wire(_)) => {}
        (_, Input::List(items)) => {
            let note = if def.ty == InputType::Number {
                format!(". Items multiply in a math node: {name}=a * b")
            } else {
                String::new()
            };
            return fail(format!(
                "{id}.{name}: expected {}; got a list of {} items. Example: {}{note}",
                accepts(def),
                items.len(),
                example(node.kind, name)
            ));
        }
        (ty, _) if ty.is_wire_only() => return wrong_type(),
        (InputType::Number, Input::Number(value)) => {
            if def.fixed && value.fract() != 0. {
                return fail(format!(
                    "{id}.{name}: expected a whole number; got {value}. Example: {}",
                    example(node.kind, name)
                ));
            }
            if !value.is_finite() || !def.in_range(*value) {
                return fail(format!(
                    "{id}.{name}: expected {}; got {value}. Example: {}",
                    range_phrase(def),
                    example(node.kind, name)
                ));
            }
        }
        (InputType::Vector, Input::Vector(value)) => {
            if value.iter().any(|v| !v.is_finite()) {
                return fail(format!(
                    "{id}.{name}: expected a vector of finite numbers; got {}. Example: {}",
                    vector(*value),
                    example(node.kind, name)
                ));
            }
            if let Some(why) = def.geometry.and_then(|g| g.refuse(*value)) {
                return fail(format!(
                    "{id}.{name}: expected {why}; got {}. Example: {}",
                    vector(*value),
                    example(node.kind, name)
                ));
            }
        }
        (InputType::Color, Input::Color(value)) => {
            if value
                .iter()
                .any(|v| !v.is_finite() || !(0. ..=1.).contains(v))
            {
                return fail(format!(
                    "{id}.{name}: expected a color with each channel 0–1; got {}. Example: {}",
                    vector(*value),
                    example(node.kind, name)
                ));
            }
        }
        (InputType::Shape, Input::Points(points)) => {
            points
                .check(|v| {
                    (!v.is_finite() || !(0. ..=1.).contains(v))
                        .then(|| format!("v {v} must be in 0–1"))
                })
                .or_else(|error| {
                    fail(format!(
                        "{id}.{name}: expected points with v 0–1; got {error}. Example: {}",
                        example(node.kind, name)
                    ))
                })?;
        }
        (InputType::Gradient, Input::Gradient(gradient)) => {
            let checked = if gradient.stops.is_empty() {
                Err(Error("no stops".into()))
            } else {
                gradient.validate()
            };
            checked.or_else(|error| {
                fail(format!(
                    "{id}.{name}: expected a gradient with 1–64 stops in order; got {error}. Example: {}",
                    example(node.kind, name)
                ))
            })?;
        }
        (InputType::Bound, Input::Number(value)) if !value.is_finite() => {
            return fail(format!(
                "{id}.{name}: expected a finite number; got {value}. Example: {}",
                example(node.kind, name)
            ))
        }
        (InputType::Bound, Input::Vector(value)) if value.iter().any(|v| !v.is_finite()) => {
            return fail(format!(
                "{id}.{name}: expected a vector of finite numbers; got {}. Example: {}",
                vector(*value),
                example(node.kind, name)
            ))
        }
        (InputType::Bound, Input::Number(_) | Input::Vector(_)) => {}
        _ => return wrong_type(),
    }
    Ok(())
}

fn math_values(id: &str, node: &Node, items: &[Input]) -> Result<()> {
    let op = node.setting("op").unwrap_or("*");
    let (fits, wanted) = if op == "-" {
        (items.len() == 2, "exactly two items")
    } else {
        (items.len() >= 2, "two or more items")
    };
    if !fits {
        return fail(format!(
            "{id}.values: expected {wanted} for {op}; got {}. Example: values=[curve1, curve2]",
            items.len()
        ));
    }
    for item in items {
        match item {
            Input::Wire(_) => {}
            Input::Number(value) if value.is_finite() => {}
            Input::Number(value) => {
                return fail(format!(
                    "{id}.values: expected finite numbers; got {value}. Example: values=[curve1, 0.5]"
                ))
            }
            _ => {
                return fail(format!(
                    "{id}.values: expected numbers and value wires; got a list holding another shape. Example: values=[curve1, 0.5]"
                ))
            }
        }
    }
    Ok(())
}

fn wires(graph: &ClipGraph, id: &str, node: &Node) -> Result<()> {
    if node.kind == Kind::Curve {
        curve_kind_inputs(graph, id, node)?;
    }
    if node.kind == Kind::Space && node.inputs.contains_key("every") {
        let kind = node.setting("kind").unwrap_or("line");
        if kind != "order" {
            return fail(format!(
                r#"{id}.every: expected no every because kind is {kind}: only an order counts its points; got {}. Example: kind="order""#,
                describe(graph, node.inputs.get("every"))
            ));
        }
    }
    let definition = definition(node.kind);
    for (name, def) in &definition.inputs {
        let Some(given) = node.inputs.get(*name) else {
            continue;
        };
        if def.fixed && !matches!(graph.resolve(given), Input::Number(_)) {
            return fail(format!(
                "{id}.{name}: expected a whole number that stays for the whole clip; got {}. Example: {}",
                describe(graph, Some(given)),
                example(node.kind, name)
            ));
        }
        for source in given.sources() {
            let input = &Input::Wire(source.to_string());
            let source_node = &graph.nodes[source];
            let produces = source_node.produces();
            let gives = graph.value_kind(source);
            let fits = match def.ty {
                InputType::Number => gives == Some("number"),
                InputType::Vector => gives == Some("vector"),
                InputType::Color => gives == Some("color"),
                InputType::Bound => gives.is_some() && gives == bound_kind(node),
                InputType::Values => gives.is_some(),
                InputType::Points => produces == Produces::Points,
                InputType::Time => source_node.kind == Kind::Time,
                InputType::Button => source_node.kind == Kind::Button,
                InputType::Coordinate => produces == Produces::Coordinate,
                InputType::Shape | InputType::Gradient | InputType::Constant => false,
            };
            if fits {
                continue;
            }
            let expected = if def.ty == InputType::Bound {
                let kind = bound_kind(node).unwrap_or("number");
                format!("a {kind} or a {kind} curve")
            } else {
                accepts(def)
            };
            let example = match (def.ty, produces) {
                (
                    InputType::Number | InputType::Vector | InputType::Values,
                    Produces::Coordinate,
                ) => {
                    format!("{name}=curve({source}, \"Ramp up\")")
                }
                (InputType::Color, Produces::Coordinate) if source_node.kind == Kind::Control => {
                    let control = source_node.setting("name").unwrap_or(source);
                    format!("{name}=control(\"{control}\", kind=\"color\")")
                }
                (InputType::Color, Produces::Coordinate) => {
                    format!("{name}=curve({source}, \"Ramp up\", gradient=\"Rainbow\")")
                }
                _ => example(node.kind, name),
            };
            return fail(format!(
                "{id}.{name}: expected {expected}; got {}. Example: {example}",
                describe(graph, Some(input))
            ));
        }
    }
    if node.kind == Kind::Math {
        let kinds: BTreeSet<&str> = node
            .inputs
            .get("values")
            .into_iter()
            .flat_map(Input::sources)
            .filter_map(|source| graph.value_kind(source))
            .collect();
        if kinds.contains("color") && kinds.contains("vector") {
            return fail(format!(
                "{id}.values: expected numbers with colors, or numbers with vectors; got a color and a vector. Example: make two math nodes"
            ));
        }
    }
    Ok(())
}

fn curve_kind_inputs(graph: &ClipGraph, id: &str, node: &Node) -> Result<()> {
    let kind = bound_kind(node).unwrap_or("number");
    if kind == "color" {
        if !node.inputs.contains_key("gradient") {
            return fail(format!(
                r#"{id}.gradient: expected a gradient because kind is color; got nothing. Example: gradient="Rainbow""#
            ));
        }
        for bound in ["low", "high"] {
            if let Some(input) = node.inputs.get(bound) {
                return fail(format!(
                    r#"{id}.{bound}: expected no {bound} because kind is color; got {}. Example: gradient="Rainbow""#,
                    describe(graph, Some(input))
                ));
            }
        }
    } else if node.inputs.contains_key("gradient") {
        return fail(format!(
            r#"{id}.gradient: expected no gradient because kind is {kind}; got a gradient. Example: kind="color""#
        ));
    }
    Ok(())
}

struct Destination<'a> {
    node: &'a str,
    input: &'a str,
    def: &'a InputDef,
    /// Reached through a math node: the unit holds, the range need not
    /// (`a + b` may sum two values that each fit).
    through_math: bool,
}
impl Destination<'_> {
    fn name(&self) -> String {
        format!("{}.{}", self.node, self.input)
    }
}

fn destinations<'a>(
    graph: &'a ClipGraph,
    value: &str,
    through_math: bool,
    out: &mut Vec<Destination<'a>>,
    depth: usize,
) {
    if depth > MAX_NODES {
        return;
    }
    for id in graph.ids_in_order() {
        let node = &graph.nodes[id];
        for (input, source) in node.wires() {
            if source != value {
                continue;
            }
            if matches!(node.kind, Kind::Curve | Kind::Mask) && matches!(input, "low" | "high") {
                destinations(graph, id, through_math, out, depth + 1);
            } else if node.kind == Kind::Math {
                destinations(graph, id, true, out, depth + 1);
            } else if let Some(def) = definition(node.kind).input(input) {
                if !out.iter().any(|d| d.node == id && d.input == input) {
                    out.push(Destination {
                        node: id,
                        input,
                        def,
                        through_math,
                    });
                }
            }
        }
    }
}

fn curve_destinations(graph: &ClipGraph, id: &str) -> Result<()> {
    let node = &graph.nodes[id];
    let mut dests = Vec::new();
    destinations(graph, id, false, &mut dests, 0);
    let mut units: Vec<Option<Unit>> = Vec::new();
    for dest in &dests {
        if !units.contains(&dest.def.unit) {
            units.push(dest.def.unit);
        }
    }
    if units.len() > 1 {
        let named: Vec<String> = dests
            .iter()
            .map(|dest| {
                let unit = dest.def.unit.map_or("no unit", Unit::name);
                format!("{} ({unit})", dest.name())
            })
            .collect();
        return fail(format!(
            "{id}: expected one unit; it feeds {}. Example: make two curves",
            list(&named)
        ));
    }
    if node.kind == Kind::Math {
        return Ok(());
    }
    dests.retain(|dest| !dest.through_math);
    let kind = bound_kind(node).unwrap_or("number");
    let Some(first) = dests.first() else {
        return Ok(());
    };
    match kind {
        "number" => {
            for (bound, empty) in [("low", 0.), ("high", 1.)] {
                let (value, given) = match node.inputs.get(bound).map(|held| graph.resolve(held)) {
                    None => (empty, format!("nothing, which reads as {empty}")),
                    Some(Input::Number(value)) => (*value, format!("{value}")),
                    Some(Input::Vector(value)) => {
                        return fail(format!(
                            "{id}.{bound}: expected a number for {}; got {}. Example: {bound}={}",
                            first.name(),
                            vector(*value),
                            bound_example(first.def, bound)
                        ))
                    }
                    Some(_) => continue,
                };
                if let Some(dest) = dests.iter().find(|dest| !dest.def.in_range(value)) {
                    return fail(format!(
                        "{id}.{bound}: expected {} for {}; got {given}. Example: {bound}={}",
                        range_phrase(dest.def),
                        dest.name(),
                        bound_example(dest.def, bound)
                    ));
                }
            }
        }
        "vector" => {
            let direction = dests.iter().find(|dest| dest.def.is_direction());
            let geometric = dests.iter().find(|dest| dest.def.geometry.is_some());
            let example = match geometric.and_then(|dest| dest.def.geometry) {
                Some(super::Geometry::Direction) => "low=(0, 1, -0.5), high=(0, 0.5, -1)",
                Some(super::Geometry::Point) => "low=(0.2, 0.5, 0.5), high=(0.8, 0.5, 0.5)",
                Some(super::Geometry::Number) | None => "low=(-3, 3, 0), high=(3, 3, 0)",
            };
            let mut ends = Vec::new();
            for bound in ["low", "high"] {
                match node.inputs.get(bound).map(|held| graph.resolve(held)) {
                    Some(Input::Vector(value)) => {
                        for dest in &dests {
                            if let Some(why) = dest.def.geometry.and_then(|g| g.refuse(*value)) {
                                return fail(format!(
                                    "{id}.{bound}: expected {why} for {}; got {}. Example: {example}",
                                    dest.name(),
                                    vector(*value)
                                ));
                            }
                        }
                        ends.push(*value);
                    }
                    Some(Input::Wire(_)) => {}
                    other => {
                        return fail(format!(
                            "{id}.{bound}: expected a vector for {}; got {}. Example: {example}",
                            first.name(),
                            describe(graph, other)
                        ))
                    }
                }
            }
            if let (Some(dest), [low, high]) = (direction, ends.as_slice()) {
                if opposite(*low, *high) {
                    return fail(format!(
                        r#"{id}: expected low and high not opposite for {}; got {} and {}. Example: rotate with kind="angle" instead"#,
                        dest.name(),
                        vector(*low),
                        vector(*high)
                    ));
                }
            }
        }
        _ => {}
    }
    Ok(())
}

#[derive(Clone, Default)]
struct Axes {
    points: bool,
    live: bool,
    clocks: BTreeSet<String>,
}

fn axes(graph: &ClipGraph, id: &str, memo: &mut HashMap<String, Axes>) -> Result<Axes> {
    if let Some(known) = memo.get(id) {
        return Ok(known.clone());
    }
    let node = &graph.nodes[id];
    let definition = definition(node.kind);
    let mut out = Axes::default();
    // A clock of one live event at a time has no event axis to meet another's.
    let own = graph.clock_key(id).filter(|_| graph.overlaps(id));
    let mut first: Option<(String, Option<&str>)> = None;
    if let Some(key) = &own {
        out.clocks.insert(key.clone());
        first = Some((key.clone(), None));
    }
    for (name, def) in &definition.inputs {
        let Some(given) = node.inputs.get(*name) else {
            continue;
        };
        for source in given.sources() {
            let carried = axes(graph, source, memo)?;
            if def.time_only && carried.points {
                return fail(format!(
                "{id}.{name}: expected one value for all points (a value or a curve over time); got a wire that varies over points from {source}. Example: {}",
                example(node.kind, name)
            ));
            }
            if carried.live && def.fixed {
                return fail(format!(
                    "{id}.{name}: expected a value fixed for the clip; got a wire a live control moves, from {source}. Example: {}",
                    example(node.kind, name)
                ));
            }
            out.points |= carried.points;
            out.live |= carried.live;
            // A period takes its newest event's value: the events stop here.
            if def.clock {
                continue;
            }
            if !node.kind.is_output() {
                for clock in &carried.clocks {
                    match &first {
                        None => first = Some((clock.clone(), Some(name))),
                        Some((seen, _)) if seen == clock => {}
                        Some((seen, from)) => {
                            let clock_name = graph.clock_name(clock);
                            let through = if source == clock_name {
                                String::new()
                            } else {
                                format!(" through {source}")
                            };
                            let seen = graph.clock_name(seen);
                            let whose = match from {
                                Some(input) => format!("{input} follows {seen}"),
                                None => format!("{id} has its own events"),
                            };
                            return fail(format!(
                            "{id}.{name}: expected wires of one clock; got {clock_name}{through} while {whose}. Example: use the same every and duration for both"
                        ));
                        }
                    }
                }
            }
            out.clocks.extend(carried.clocks);
        }
    }
    if node.kind.is_live() {
        out.live = true;
    }
    match definition.output {
        Produces::Points => out.points = false,
        _ if node.kind.varies_over_points() => out.points = true,
        _ => {}
    }
    memo.insert(id.to_string(), out.clone());
    Ok(out)
}

fn bound_kind(node: &Node) -> Option<&str> {
    match node.kind {
        Kind::Curve => Some(node.setting("kind").unwrap_or("number")),
        Kind::Mask => Some("number"),
        _ => None,
    }
}

fn list(items: &[impl AsRef<str>]) -> String {
    joined(items, "and")
}

fn either(items: &[impl AsRef<str>]) -> String {
    joined(items, "or")
}

fn joined(items: &[impl AsRef<str>], word: &str) -> String {
    match items {
        [] => String::new(),
        [one] => one.as_ref().to_string(),
        [rest @ .., last] => {
            let rest: Vec<&str> = rest.iter().map(AsRef::as_ref).collect();
            format!("{} {word} {}", rest.join(", "), last.as_ref())
        }
    }
}

fn vector(v: [f64; 3]) -> String {
    format!("({},{},{})", v[0], v[1], v[2])
}

fn opposite(a: [f64; 3], b: [f64; 3]) -> bool {
    let length = |v: [f64; 3]| (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    let dot = a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    dot / (length(a) * length(b)) <= -1. + 1e-9
}

fn describe(graph: &ClipGraph, input: Option<&Input>) -> String {
    match input {
        None => "nothing".into(),
        Some(Input::Number(value)) => format!("{value}"),
        Some(Input::Vector(value)) | Some(Input::Color(value)) => vector(*value),
        Some(Input::Points(_)) => "points".into(),
        Some(Input::Gradient(_)) => "a gradient".into(),
        Some(Input::List(items)) => format!("a list of {} items", items.len()),
        Some(Input::Wire(source)) => match graph.nodes.get(source) {
            None => format!("a wire to {source}, which is not in the graph"),
            Some(node) => match node.produces() {
                Produces::Points => format!("a points wire from {source}"),
                Produces::Coordinate => format!("a coordinate wire from {source}"),
                Produces::Value => format!(
                    "a {} wire from {source}",
                    graph.value_kind(source).unwrap_or("number")
                ),
                Produces::Output => format!("a wire from the output node {source}"),
            },
        },
    }
}

fn accepts(def: &InputDef) -> String {
    let unit = def.unit.map_or("", Unit::name);
    match def.ty {
        InputType::Number => {
            let range = match def.range {
                Some([Some(min), Some(max)]) => format!(" {min}–{max}"),
                Some([Some(min), None]) if def.above_min => format!(" above {min}"),
                Some([Some(min), None]) => format!(" from {min}"),
                _ => String::new(),
            };
            format!("a number{range} ({unit}) or a number curve")
        }
        InputType::Vector if def.is_direction() => {
            format!("a direction that is not zero ({unit}) or a vector curve")
        }
        InputType::Vector if def.geometry.is_some() => {
            "a point in the selection (u, v, z) each 0–1 or a vector curve".into()
        }
        InputType::Vector => format!("a vector ({unit}) or a vector curve"),
        InputType::Color => "a color (r, g, b) with each channel 0–1 or a color curve".into(),
        InputType::Shape => "a shape: points or a curve preset name".into(),
        InputType::Gradient => "a gradient".into(),
        InputType::Points => "a points wire".into(),
        InputType::Time => "a time wire".into(),
        InputType::Button => "a button wire".into(),
        InputType::Values => "a list of two or more numbers and value wires".into(),
        InputType::Coordinate => "a coordinate wire".into(),
        InputType::Bound => "a number or a vector".into(),
        InputType::Constant => "a finite number, or three, such as 0.5 or (0.57, 0, 0.82)".into(),
    }
}

fn range_phrase(def: &InputDef) -> String {
    let noun = match def.unit {
        Some(Unit::Share) => "a share",
        Some(Unit::Beats) => "beats",
        Some(Unit::Degrees) => "degrees",
        Some(Unit::Metres) => "metres",
        Some(Unit::Hz) => "Hz",
        Some(Unit::Points) => "points",
        Some(Unit::Uvz) => "a vector",
        Some(Unit::Rgb) => "a color channel",
        None => "a number",
    };
    match def.range {
        Some([Some(min), Some(max)]) => format!("{noun} between {min} and {max}"),
        Some([Some(min), None]) if def.above_min => format!("{noun} above {min}"),
        Some([Some(min), None]) => format!("{noun} of at least {min}"),
        _ => format!("a finite number of {noun}"),
    }
}

fn example(kind: Kind, input: &str) -> String {
    let value = definition(kind).input(input).map_or("", |def| def.example);
    match (kind, input) {
        (Kind::Time, "every") => {
            format!("every={value}, or leave it out for once over the clip")
        }
        _ => format!("{input}={value}"),
    }
}

fn bound_example(def: &InputDef, bound: &str) -> &'static str {
    let low = bound == "low";
    match def.unit {
        // An angle with no range is a phase: it wraps at 360, so a sweep
        // over half an event is the example. An aim angle swings about 0.
        Some(Unit::Degrees) if def.range.is_none() => {
            if low {
                "0"
            } else {
                "180"
            }
        }
        Some(Unit::Degrees) => {
            if low {
                "-30"
            } else {
                "30"
            }
        }
        Some(Unit::Beats) => {
            if low {
                "0.5"
            } else {
                "1"
            }
        }
        Some(Unit::Hz) => {
            if def
                .range
                .is_some_and(|[_, max]| max.is_some_and(|m| m <= super::MAX_STROBE_HZ))
            {
                if low {
                    "4"
                } else {
                    "14"
                }
            } else if low {
                "60"
            } else {
                "300"
            }
        }
        Some(Unit::Metres) => {
            if low {
                "-1"
            } else {
                "1"
            }
        }
        Some(Unit::Points) => {
            if low {
                "1"
            } else {
                "4"
            }
        }
        _ => {
            if low {
                "0"
            } else {
                "1"
            }
        }
    }
}
