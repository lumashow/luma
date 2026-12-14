use super::heads::{SplitBy, Units};
use super::kernels::{Kernel, AIM_MIRRORS};
use super::{ClipGraph, Input, Kind, Node as ClipNode};
use crate::mapping::head_of;
use crate::{
    Binding, Body, Cell, Channels, Curve, Definition, Domain, Error, Frame, Gradient, Graph, Node,
    Output, Rate, Result, Signal, SignalType, Unit, Value, ValueType,
};
use ndarray::Array3;
use std::collections::{BTreeMap, BTreeSet, HashMap};

const DEFAULT_DIRECTION: [f64; 3] = [0., 0.766, -0.643];

/// A lowered value wire: one binding per component (a number uses the
/// first), and the clocks it follows, by key: at most one whose live events
/// it carries on the channel axis, and any number of one live event at a
/// time.
#[derive(Clone)]
struct Lowered {
    parts: [Binding; 3],
    clocks: Clocks,
}

type Clocks = BTreeSet<String>;

#[derive(Clone)]
struct Heads {
    units: Units,
    /// Per cell, the unit's (folded) position: (points, time, 3).
    positions: Binding,
    unfolded: Binding,
    mirrors: Vec<Mirror>,
    shuffle: Option<(Binding, Clocks)>,
    point_index: Vec<usize>,
    in_canvas: bool,
}

#[derive(Clone)]
struct Mirror {
    folded: Binding,
    direction: Binding,
}

#[derive(Clone)]
struct Events {
    progress: Binding,
    present: Binding,
    index: Binding,
    /// Whether several may be live at once, so the events lie on the
    /// channel axis; else there is one, the newest begun.
    overlap: bool,
}

struct Lowering<'a> {
    graph: &'a ClipGraph,
    /// The clip's length in beats: the duration of a time node with
    /// neither `every` nor `duration`.
    clip_duration: f64,
    cells: Vec<Cell>,
    places: Option<Places>,
    fixtures: Domain,
    nodes: BTreeMap<String, Node>,
    clocks: HashMap<String, Events>,
    values: HashMap<String, Lowered>,
    heads: HashMap<String, Heads>,
}

fn number(value: f64) -> Binding {
    Value::Number(value).into()
}
fn output(node: &str, name: &str) -> Binding {
    Binding::Connection {
        node: node.into(),
        output: name.into(),
    }
}
fn constant(value: f64) -> Lowered {
    Lowered {
        parts: std::array::from_fn(|_| number(value)),
        clocks: Clocks::new(),
    }
}
fn constant3(value: [f64; 3]) -> Lowered {
    Lowered {
        parts: value.map(number),
        clocks: Clocks::new(),
    }
}
fn component(lowered: &Lowered, c: usize) -> Lowered {
    Lowered {
        parts: std::array::from_fn(|_| lowered.parts[c].clone()),
        clocks: lowered.clocks.clone(),
    }
}

/// The checker allows at most one clock with
/// overlapping events outside an output node.
fn clocks_of<'a>(clocks: impl IntoIterator<Item = &'a Clocks>) -> Clocks {
    clocks.into_iter().flatten().cloned().collect()
}

impl Lowering<'_> {
    fn node(&self, id: &str) -> &ClipNode {
        &self.graph.nodes[id]
    }

    fn kernel(&mut self, kernel: Kernel, inputs: Vec<(&str, Binding)>) -> String {
        let id = format!("k{}", self.nodes.len());
        self.nodes.insert(
            id.clone(),
            Node {
                definition: kernel.id().into(),
                inputs: inputs.into_iter().map(|(k, v)| (k.into(), v)).collect(),
            },
        );
        id
    }

    fn kernel_named(&mut self, kernel: Kernel, inputs: Vec<(String, Binding)>) -> String {
        let id = format!("k{}", self.nodes.len());
        self.nodes.insert(
            id.clone(),
            Node {
                definition: kernel.id().into(),
                inputs: inputs.into_iter().collect(),
            },
        );
        id
    }

    fn library_node(&mut self, definition: &str, inputs: Vec<(&str, Binding)>) -> String {
        let id = format!("k{}", self.nodes.len());
        self.nodes.insert(
            id.clone(),
            Node {
                definition: definition.into(),
                inputs: inputs.into_iter().map(|(k, v)| (k.into(), v)).collect(),
            },
        );
        id
    }

    fn field(&self, values: Vec<f64>, width: usize) -> Result<Binding> {
        let heads = self.cells.len();
        let channels = Channels::components(width)?;
        Ok(Value::Signal(Signal::new(
            Array3::from_shape_vec((heads, 1, width), values).expect("field shape"),
            Unit::Number,
            channels,
            Some(self.fixtures.clone()),
        )?)
        .into())
    }
    fn index_field(&self, values: &[usize]) -> Result<Binding> {
        self.field(values.iter().map(|v| *v as f64).collect(), 1)
    }

    fn number(&mut self, id: &str, input: &str, empty: f64) -> Result<Lowered> {
        match self.node(id).inputs.get(input).cloned() {
            None => Ok(constant(empty)),
            Some(item) => self.item(id, input, &item),
        }
    }

    fn item(&mut self, id: &str, input: &str, item: &Input) -> Result<Lowered> {
        match item {
            Input::Number(value) => Ok(constant(*value)),
            Input::Wire(source) => self.value(source),
            _ => Err(Error(format!("{id}.{input}: expected a number"))),
        }
    }

    fn triple(&mut self, id: &str, input: &str, empty: [f64; 3]) -> Result<Lowered> {
        match self.node(id).inputs.get(input) {
            None => Ok(constant3(empty)),
            Some(Input::Vector(value) | Input::Color(value)) => Ok(constant3(*value)),
            Some(Input::Wire(source)) => {
                let source = source.clone();
                self.value(&source)
            }
            Some(_) => Err(Error(format!("{id}.{input}: expected a vector"))),
        }
    }

    fn optional_triple(&mut self, id: &str, input: &str) -> Result<Option<Lowered>> {
        if self.node(id).inputs.contains_key(input) {
            self.triple(id, input, [0.; 3]).map(Some)
        } else {
            Ok(None)
        }
    }

    fn wire(&self, id: &str, input: &str) -> Option<String> {
        self.node(id)
            .inputs
            .get(input)
            .and_then(Input::source)
            .map(str::to_string)
    }

    fn value(&mut self, id: &str) -> Result<Lowered> {
        if let Some(known) = self.values.get(id) {
            return Ok(known.clone());
        }
        let lowered = match self.node(id).kind {
            Kind::Time => self.time(id)?,
            Kind::Space => self.space(id)?,
            Kind::Random => self.random(id)?,
            Kind::Audio => self.audio(id)?,
            Kind::Control | Kind::Button => self.live(id),
            Kind::Curve => self.curve(id)?,
            Kind::Mask => self.mask(id)?,
            Kind::Math => self.math(id)?,
            Kind::Value => match self.node(id).inputs.get("value") {
                Some(Input::Number(value)) => constant(*value),
                Some(Input::Vector(value) | Input::Color(value)) => constant3(*value),
                _ => return Err(Error(format!("{id}.value: expected a number or three"))),
            },
            kind => {
                return Err(Error(format!(
                    "{id}: a {} node gives no value",
                    kind.name()
                )))
            }
        };
        self.values.insert(id.to_string(), lowered.clone());
        Ok(lowered)
    }

    fn axis<'l>(&self, lowered: &'l Lowered) -> Option<&'l String> {
        lowered
            .clocks
            .iter()
            .find(|clock| self.clocks[*clock].overlap)
    }

    fn clock_table(&mut self, period: &Lowered) -> String {
        let period = match self.axis(period) {
            None => period.parts[0].clone(),
            Some(clock) => {
                let events = self.clocks[clock].clone();
                let newest = self.kernel(
                    Kernel::Newest,
                    vec![
                        ("value", period.parts[0].clone()),
                        ("present", events.present),
                        ("progress", events.progress),
                    ],
                );
                output(&newest, "value")
            }
        };
        self.kernel(Kernel::ClockTable, vec![("period", period)])
    }

    fn events(&mut self, id: &str) -> Result<(Events, String)> {
        let key = self.graph.clock_key(id).ok_or_else(|| {
            Error(format!(
                "{id}: a time node without every or on has no events"
            ))
        })?;
        if let Some(known) = self.clocks.get(&key) {
            return Ok((known.clone(), key));
        }
        let overlap = self.graph.overlaps(id);
        let lasts = self.node(id).inputs.contains_key("duration");
        let (every, on) = match self.wire(id, "on") {
            Some(button) => (None, self.live_input(&button) as f64),
            None => {
                let every = self.number(id, "every", 1.)?;
                (Some(self.clock_table(&every)), -1.)
            }
        };
        let duration = if lasts {
            let duration = self.duration(id)?;
            Some(self.clock_table(&duration))
        } else {
            every.clone()
        };
        let table = |table: Option<String>| table.map_or(number(1.), |id| output(&id, "value"));
        let events = self.kernel(
            Kernel::Events,
            vec![
                ("every", table(every)),
                ("duration", table(duration)),
                ("on", number(on)),
                ("single", number(if overlap { 0. } else { 1. })),
            ],
        );
        let lowered = Events {
            progress: output(&events, "progress"),
            present: output(&events, "present"),
            index: output(&events, "index"),
            overlap,
        };
        self.clocks.insert(key.clone(), lowered.clone());
        Ok((lowered, key))
    }

    fn duration(&mut self, id: &str) -> Result<Lowered> {
        let node = self.node(id);
        if node.inputs.contains_key("duration") {
            self.number(id, "duration", 1.)
        } else if node.inputs.contains_key("every") {
            self.number(id, "every", 1.)
        } else {
            Ok(constant(self.clip_duration))
        }
    }

    fn live_input(&self, id: &str) -> usize {
        self.graph
            .live_inputs()
            .iter()
            .position(|input| input.node == id)
            .expect("a live node is among the graph's live inputs")
    }

    fn time(&mut self, id: &str) -> Result<Lowered> {
        let node = self.node(id).clone();
        let (progress, clocks) = if self.graph.clock_key(id).is_some() {
            let (events, clock) = self.events(id)?;
            (events.progress, Clocks::from([clock]))
        } else if node.inputs.contains_key("duration") {
            // Once, `duration` beats long from the clip start; past its end
            // the clock runs on above 1, so curves hold their last value.
            let duration = self.number(id, "duration", 1.)?;
            let table = self.clock_table(&duration);
            let turns = self.kernel(Kernel::Clock, vec![("table", output(&table, "value"))]);
            (output(&turns, "value"), Clocks::new())
        } else {
            (
                output(&self.kernel(Kernel::ClipProgress, vec![]), "value"),
                Clocks::new(),
            )
        };
        if !node.inputs.contains_key("delay") && !node.inputs.contains_key("phase") {
            return Ok(Lowered {
                parts: std::array::from_fn(|_| progress.clone()),
                clocks,
            });
        }
        let delay = self.number(id, "delay", 0.)?;
        let duration = self.duration(id)?;
        let phase = self.number(id, "phase", 0.)?;
        let has_phase = node.inputs.contains_key("phase");
        let shifted = self.kernel(
            Kernel::Shift,
            vec![
                ("progress", progress),
                ("delay", delay.parts[0].clone()),
                ("duration", duration.parts[0].clone()),
                ("phase", phase.parts[0].clone()),
                ("has_phase", number(if has_phase { 1. } else { 0. })),
            ],
        );
        Ok(Lowered {
            parts: std::array::from_fn(|_| output(&shifted, "value")),
            clocks: clocks_of([&clocks, &delay.clocks, &phase.clocks]),
        })
    }

    fn space(&mut self, id: &str) -> Result<Lowered> {
        let heads = self.heads_input(id)?;
        let node = self.node(id).clone();
        let kind = match node.setting("kind").unwrap_or("line") {
            "order" => 1.,
            "radial" => 2.,
            "angle" => 3.,
            _ => 0.,
        };
        let wrap = node.setting("wrap") == Some("yes");
        let every = match node
            .inputs
            .get("every")
            .map(|held| self.graph.resolve(held))
        {
            Some(Input::Number(every)) => *every,
            _ => 0.,
        };
        let direction = self.optional_triple(id, "direction")?;
        let centre = self.triple(id, "centre", [0.5; 3])?;
        let rank = match &heads.shuffle {
            Some(_) => self.rank(&heads)?,
            None => number(0.),
        };
        let unit = self.index_field(&heads.units.unit)?;
        let span = self.index_field(&heads.units.span)?;
        let point_index = self.index_field(&heads.point_index)?;
        let use_index = heads.in_canvas && direction.is_none() && heads.mirrors.is_empty();
        let dir = direction.clone().unwrap_or_else(|| constant(0.));
        let ports = vec![
            ("positions".to_string(), heads.positions.clone()),
            ("base".into(), heads.unfolded.clone()),
            ("unit".into(), unit),
            ("span".into(), span),
            ("rank".into(), rank),
            ("point_index".into(), point_index),
            ("dir_x".into(), dir.parts[0].clone()),
            ("dir_y".into(), dir.parts[1].clone()),
            ("dir_z".into(), dir.parts[2].clone()),
            ("centre_x".into(), centre.parts[0].clone()),
            ("centre_y".into(), centre.parts[1].clone()),
            ("centre_z".into(), centre.parts[2].clone()),
            ("kind".into(), number(kind)),
            (
                "has_direction".into(),
                number(if direction.is_some() { 1. } else { 0. }),
            ),
            ("wrap".into(), number(if wrap { 1. } else { 0. })),
            (
                "shuffled".into(),
                number(if heads.shuffle.is_some() { 1. } else { 0. }),
            ),
            ("use_index".into(), number(if use_index { 1. } else { 0. })),
            ("every".into(), number(every)),
        ];
        let axis = self.kernel_named(Kernel::Axis, ports);
        let shuffled = heads
            .shuffle
            .as_ref()
            .map(|(_, clocks)| clocks.clone())
            .unwrap_or_default();
        if !["at", "shift", "scale"]
            .iter()
            .any(|k| node.inputs.contains_key(*k))
        {
            return Ok(Lowered {
                parts: std::array::from_fn(|_| output(&axis, "value")),
                clocks: shuffled,
            });
        }
        let at = self.number(id, "at", 0.)?;
        let shift = self.number(id, "shift", 0.)?;
        let scale = self.number(id, "scale", 1.)?;
        let slid = self.kernel(
            Kernel::Slide,
            vec![
                ("a", output(&axis, "value")),
                ("at", at.parts[0].clone()),
                ("shift", shift.parts[0].clone()),
                ("scale", scale.parts[0].clone()),
                ("wrap", number(if wrap { 1. } else { 0. })),
            ],
        );
        Ok(Lowered {
            parts: std::array::from_fn(|_| output(&slid, "value")),
            clocks: clocks_of([&shuffled, &at.clocks, &shift.clocks, &scale.clocks]),
        })
    }

    fn rank(&mut self, heads: &Heads) -> Result<Binding> {
        let index = match &heads.shuffle {
            Some((index, _)) => index.clone(),
            None => number(0.),
        };
        let rank = self.kernel(
            Kernel::Rank,
            vec![
                ("index", index),
                ("positions", heads.positions.clone()),
                ("base", heads.unfolded.clone()),
                ("unit", self.index_field(&heads.units.unit)?),
                ("span", self.index_field(&heads.units.span)?),
                ("first", self.index_field(&heads.units.first)?),
                ("point_index", self.index_field(&heads.point_index)?),
            ],
        );
        Ok(output(&rank, "value"))
    }

    fn random(&mut self, id: &str) -> Result<Lowered> {
        let heads = self.heads_input(id)?;
        let (turns, clocks) = match self.wire(id, "time") {
            Some(source) if self.graph.clock_key(&source).is_some() => {
                let (events, clock) = self.events(&source)?;
                let inputs = &self.node(&source).inputs;
                let shifted = inputs.contains_key("delay") || inputs.contains_key("phase");
                let (progress, clocks) = if shifted {
                    let delay = self.number(&source, "delay", 0.)?;
                    let duration = self.duration(&source)?;
                    let phase = self.number(&source, "phase", 0.)?;
                    let own = self.kernel(
                        Kernel::Shift,
                        vec![
                            ("progress", events.progress),
                            ("delay", delay.parts[0].clone()),
                            ("duration", duration.parts[0].clone()),
                            ("phase", phase.parts[0].clone()),
                            ("has_phase", number(2.)),
                        ],
                    );
                    (
                        output(&own, "value"),
                        clocks_of([&Clocks::from([clock]), &delay.clocks, &phase.clocks]),
                    )
                } else {
                    (events.progress, Clocks::from([clock]))
                };
                let turns = self.kernel(
                    Kernel::Math,
                    vec![("a", events.index), ("b", progress), ("op", number(1.))],
                );
                (output(&turns, "value"), clocks)
            }
            _ => (number(0.), Clocks::new()),
        };
        let glide = self.number(id, "glide", 0.)?;
        let uniform = !self.node(id).inputs.contains_key("scale");
        let scale = self.number(id, "scale", 1.)?;
        let contrast = self.number(id, "contrast", 0.)?;
        let salt = super::random::fnv(id);
        let span = self.index_field(&heads.units.span)?;
        let point_index = self.index_field(&heads.point_index)?;
        let random = self.kernel(
            Kernel::Random,
            vec![
                ("positions", heads.positions.clone()),
                ("span", span),
                ("point_index", point_index),
                ("turns", turns),
                ("glide", glide.parts[0].clone()),
                ("scale", scale.parts[0].clone()),
                ("contrast", contrast.parts[0].clone()),
                ("uniform", number(if uniform { 1. } else { 0. })),
                ("salt_lo", number((salt & 0xffff_ffff) as f64)),
                ("salt_hi", number((salt >> 32) as f64)),
            ],
        );
        Ok(Lowered {
            parts: std::array::from_fn(|_| output(&random, "value")),
            clocks: clocks_of([&clocks, &glide.clocks, &scale.clocks, &contrast.clocks]),
        })
    }

    fn audio(&mut self, id: &str) -> Result<Lowered> {
        let hz = |this: &Self, input: &str, empty: f64| {
            match this.node(id).inputs.get(input).map(|held| this.graph.resolve(held)) {
            None => Ok(empty),
            Some(Input::Number(hz)) => Ok(*hz),
            Some(_) => Err(Error(format!(
                "{id}.{input}: a band that moves over time does not play yet; use a value such as {input}={empty}"
            ))),
        }
        };
        let (empty_low, empty_high) = crate::presets::empty_band();
        let low = hz(self, "low_hz", empty_low)?;
        let high = hz(self, "high_hz", empty_high)?;
        // The band's level, 0–1 over the whole track.
        let energy = self.library_node(
            "band_energy",
            vec![("low_hz", number(low)), ("high_hz", number(high))],
        );
        Ok(Lowered {
            parts: std::array::from_fn(|_| output(&energy, "value")),
            clocks: Clocks::new(),
        })
    }

    fn live(&mut self, id: &str) -> Lowered {
        let inputs = self.graph.live_inputs();
        let at = self.live_input(id);
        let first: usize = inputs[..at].iter().map(|input| input.kind.width()).sum();
        let parts: Vec<Binding> = (first..first + inputs[at].kind.width())
            .map(|index| {
                let value = self.library_node("control", vec![("index", number(index as f64))]);
                output(&value, "value")
            })
            .collect();
        Lowered {
            parts: std::array::from_fn(|c| parts[c.min(parts.len() - 1)].clone()),
            clocks: Clocks::new(),
        }
    }

    fn curve(&mut self, id: &str) -> Result<Lowered> {
        let node = self.node(id).clone();
        let source = self
            .wire(id, "x")
            .ok_or_else(|| Error(format!("{id}.x: expected a coordinate wire")))?;
        let x = self.value(&source)?;
        let kind = node.setting("kind").unwrap_or("number");
        let (low, high, code) = match kind {
            "vector" => (
                self.triple(id, "low", [0.; 3])?,
                self.triple(id, "high", [0.; 3])?,
                1.,
            ),
            "color" => (constant(0.), constant(0.), 2.),
            _ => (
                self.number(id, "low", 0.)?,
                self.number(id, "high", 1.)?,
                0.,
            ),
        };
        let shape = match node.inputs.get("shape") {
            Some(Input::Points(points)) => points.clone(),
            _ => Curve::linear(vec![[0., 0.], [1., 1.]]),
        };
        let gradient = match node.inputs.get("gradient") {
            Some(Input::Gradient(gradient)) => gradient.clone(),
            _ => Gradient::default(),
        };
        let curve = self.kernel(
            Kernel::Curve,
            vec![
                ("x", x.parts[0].clone()),
                ("low_x", low.parts[0].clone()),
                ("low_y", low.parts[1].clone()),
                ("low_z", low.parts[2].clone()),
                ("high_x", high.parts[0].clone()),
                ("high_y", high.parts[1].clone()),
                ("high_z", high.parts[2].clone()),
                ("shape", Value::Points(shape).into()),
                ("gradient", Value::Gradient(gradient).into()),
                ("kind", number(code)),
            ],
        );
        Ok(Lowered {
            parts: [
                output(&curve, "x"),
                output(&curve, "y"),
                output(&curve, "z"),
            ],
            clocks: clocks_of([&x.clocks, &low.clocks, &high.clocks]),
        })
    }

    fn mask(&mut self, id: &str) -> Result<Lowered> {
        let node = self.node(id).clone();
        let source = self
            .wire(id, "x")
            .ok_or_else(|| Error(format!("{id}.x: expected a coordinate wire")))?;
        let x = self.value(&source)?;
        let has_start_in = node.inputs.contains_key("start");
        let has_end_in = node.inputs.contains_key("end");
        let (has_start, has_end) = if !has_start_in && !has_end_in {
            (true, true)
        } else {
            (has_start_in, has_end_in)
        };
        let start = self.number(id, "start", 0.)?;
        let end = self.number(id, "end", 1.)?;
        let soft = self.number(id, "soft", 0.)?;
        let low = self.number(id, "low", 0.)?;
        let high = self.number(id, "high", 1.)?;
        let mask = self.kernel(
            Kernel::Mask,
            vec![
                ("x", x.parts[0].clone()),
                ("start", start.parts[0].clone()),
                ("end", end.parts[0].clone()),
                ("soft", soft.parts[0].clone()),
                ("low", low.parts[0].clone()),
                ("high", high.parts[0].clone()),
                ("has_start", number(if has_start { 1. } else { 0. })),
                ("has_end", number(if has_end { 1. } else { 0. })),
            ],
        );
        Ok(Lowered {
            parts: std::array::from_fn(|_| output(&mask, "value")),
            clocks: clocks_of([
                &x.clocks,
                &start.clocks,
                &end.clocks,
                &soft.clocks,
                &low.clocks,
                &high.clocks,
            ]),
        })
    }

    fn math(&mut self, id: &str) -> Result<Lowered> {
        let node = self.node(id).clone();
        let op = match node.setting("op").unwrap_or("*") {
            "+" => 1.,
            "-" => 2.,
            "max" => 3.,
            "min" => 4.,
            _ => 0.,
        };
        let Some(Input::List(items)) = node.inputs.get("values") else {
            return Err(Error(format!("{id}.values: expected a list")));
        };
        let wide = self.graph.value_kind(id) != Some("number");
        let mut so_far: Option<Lowered> = None;
        for item in items {
            let item = self.item(id, "values", item)?;
            so_far = Some(match so_far {
                None => item,
                Some(left) => {
                    let parts = if wide {
                        let mut parts = Vec::with_capacity(3);
                        for c in 0..3 {
                            let k = self.kernel(
                                Kernel::Math,
                                vec![
                                    ("a", left.parts[c].clone()),
                                    ("b", item.parts[c].clone()),
                                    ("op", number(op)),
                                ],
                            );
                            parts.push(output(&k, "value"));
                        }
                        <[Binding; 3]>::try_from(parts).expect("three parts")
                    } else {
                        let k = self.kernel(
                            Kernel::Math,
                            vec![
                                ("a", left.parts[0].clone()),
                                ("b", item.parts[0].clone()),
                                ("op", number(op)),
                            ],
                        );
                        std::array::from_fn(|_| output(&k, "value"))
                    };
                    Lowered {
                        parts,
                        clocks: clocks_of([&left.clocks, &item.clocks]),
                    }
                }
            });
        }
        so_far.ok_or_else(|| Error(format!("{id}.values: expected two or more items")))
    }

    fn base_heads(&self) -> Result<Heads> {
        let positions = self.field(self.cells.iter().flat_map(|c| c.uvz).collect(), 3)?;
        let units = Units::base(&self.cells);
        let point_index = match &self.places {
            Some(places) => places.index.clone(),
            None => vec![0; self.cells.len()],
        };
        Ok(Heads {
            units,
            unfolded: positions.clone(),
            positions,
            mirrors: Vec::new(),
            shuffle: None,
            point_index,
            in_canvas: false,
        })
    }

    fn heads_input(&mut self, id: &str) -> Result<Heads> {
        match self.wire(id, "points") {
            Some(source) => self.heads(&source),
            None => self.base_heads(),
        }
    }

    fn heads(&mut self, id: &str) -> Result<Heads> {
        if let Some(known) = self.heads.get(id) {
            return Ok(known.clone());
        }
        let mut heads = self.heads_input(id)?;
        let node = self.node(id).clone();
        match node.kind {
            Kind::Mirror => {
                let direction = self.optional_triple(id, "direction")?;
                let at = self.number(id, "at", 0.5)?;
                let plane = direction.clone().unwrap_or_else(|| constant(0.));
                let fold = self.kernel(
                    Kernel::Fold,
                    vec![
                        ("positions", heads.positions.clone()),
                        ("base", heads.unfolded.clone()),
                        ("span", self.index_field(&heads.units.span)?),
                        ("normal_x", plane.parts[0].clone()),
                        ("normal_y", plane.parts[1].clone()),
                        ("normal_z", plane.parts[2].clone()),
                        ("at", at.parts[0].clone()),
                        (
                            "has_normal",
                            number(if direction.is_some() { 1. } else { 0. }),
                        ),
                    ],
                );
                heads.positions = output(&fold, "positions");
                heads.mirrors.push(Mirror {
                    folded: output(&fold, "folded"),
                    direction: output(&fold, "normal"),
                });
            }
            Kind::Group => {
                let size = match node.inputs.get("size").map(|held| self.graph.resolve(held)) {
                    None => None,
                    Some(Input::Number(size)) => Some(size.round().max(1.) as usize),
                    Some(_) => {
                        return Err(Error(format!(
                            "{id}.size: a group size that moves over time does not play yet; use a value such as size=2"
                        )))
                    }
                };
                heads.units = heads.units.group(&self.cells, size);
                if self.places.is_some() {
                    heads.point_index = match size {
                        None => vec![0; self.cells.len()],
                        Some(chunk) => heads.point_index.iter().map(|i| i / chunk).collect(),
                    };
                }
                let unit = self.index_field(&heads.units.unit)?;
                let unit_field = unit.clone();
                let group = self.kernel(
                    Kernel::Group,
                    vec![("positions", heads.positions.clone()), ("unit", unit)],
                );
                heads.positions = output(&group, "positions");
                if heads.mirrors.is_empty() {
                    heads.unfolded = heads.positions.clone();
                } else {
                    let base = self.kernel(
                        Kernel::Group,
                        vec![("positions", heads.unfolded.clone()), ("unit", unit_field)],
                    );
                    heads.unfolded = output(&base, "positions");
                }
            }
            Kind::Split => {
                let by = match node.setting("by") {
                    Some("group") => SplitBy::Group,
                    _ => SplitBy::Fixture,
                };
                heads.units = heads.units.split(&self.cells, by);
                if by == SplitBy::Fixture {
                    if let Some(places) = &self.places {
                        // Inside each projector, points sit at their 2D canvas
                        // unit coordinates: X along +U, Y along +Z.
                        let canvas: Vec<f64> = places
                            .index
                            .iter()
                            .zip(&places.count)
                            .flat_map(|(&i, &count)| {
                                let [ux, uy] = places.shape.unit(i, count);
                                [ux, 0., uy]
                            })
                            .collect();
                        let canvas_field = self.field(canvas, 3)?;
                        heads.positions = canvas_field.clone();
                        heads.unfolded = canvas_field;
                        heads.mirrors.clear();
                        heads.in_canvas = true;
                    } else {
                        heads.unfolded = heads.positions.clone();
                    }
                } else {
                    // A new span is measured where its points now stand: after
                    // a mirror, a group on the folded side is its image's ruler.
                    heads.unfolded = heads.positions.clone();
                }
            }
            Kind::Shuffle => {
                heads.shuffle = Some(match self.wire(id, "time") {
                    Some(source) if self.graph.clock_key(&source).is_some() => {
                        let (events, clock) = self.events(&source)?;
                        (events.index, Clocks::from([clock]))
                    }
                    _ => (number(0.), Clocks::new()),
                });
            }
            kind => {
                return Err(Error(format!(
                    "{id}: a {} node gives no heads",
                    kind.name()
                )))
            }
        }
        self.heads.insert(id.to_string(), heads.clone());
        Ok(heads)
    }

    fn times(&mut self, a: &Binding, b: &Binding) -> Binding {
        let k = self.kernel(
            Kernel::Math,
            vec![("a", a.clone()), ("b", b.clone()), ("op", number(0.))],
        );
        output(&k, "value")
    }

    fn product(&mut self, factors: &[Binding]) -> Binding {
        let mut out: Option<Binding> = None;
        for factor in factors {
            out = Some(match out {
                None => factor.clone(),
                Some(so_far) => self.times(&so_far, factor),
            });
        }
        out.unwrap_or_else(|| number(1.))
    }

    fn layer(
        &mut self,
        parts: Vec<Vec<Lowered>>,
        alpha: Lowered,
        over: bool,
    ) -> Result<(Vec<Binding>, Binding)> {
        let followed = clocks_of(parts.iter().flatten().chain([&alpha]).map(|l| &l.clocks));
        let alpha_axis = self.axis(&alpha).cloned();
        let carries =
            |this: &Self, l: &Lowered, clock: &str| this.axis(l).is_some_and(|axis| axis == clock);
        let mut out: Vec<Vec<Binding>> = parts
            .iter()
            .map(|factors| {
                let mut kept: Vec<Binding> = factors
                    .iter()
                    .filter(|l| self.axis(l).is_none())
                    .map(|l| l.parts[0].clone())
                    .collect();
                if !over && alpha_axis.is_none() {
                    kept.push(alpha.parts[0].clone());
                }
                kept
            })
            .collect();
        let mut alphas: Vec<Binding> = if alpha_axis.is_none() {
            vec![alpha.parts[0].clone()]
        } else {
            vec![]
        };
        for clock in followed {
            let events = self.clocks[&clock].clone();
            if !events.overlap {
                alphas.push(events.present);
                continue;
            }
            let alpha_carried = alpha_axis.as_deref() == Some(clock.as_str());
            let weight = if alpha_carried {
                alpha.parts[0].clone()
            } else {
                number(1.)
            };
            let over_flag = number(if over { 1. } else { 0. });
            let present = events.present.clone();
            let combine = |this: &mut Self, value: Binding| {
                this.kernel(
                    Kernel::Combine,
                    vec![
                        ("value", value),
                        ("weight", weight.clone()),
                        ("present", present.clone()),
                        ("over", over_flag.clone()),
                    ],
                )
            };
            let presence = combine(self, number(1.));
            alphas.push(output(&presence, "alpha"));
            for (p, factors) in parts.iter().enumerate() {
                let mut own: Vec<Binding> = factors
                    .iter()
                    .filter(|l| carries(self, l, &clock))
                    .map(|l| l.parts[0].clone())
                    .collect();
                // Light is premultiplied, so a clock that carries alpha
                // scales every part.
                if !over && alpha_carried {
                    own.push(alpha.parts[0].clone());
                }
                if own.is_empty() {
                    continue;
                }
                let value = self.product(&own);
                let combined = combine(self, value);
                out[p].push(output(&combined, "value"));
            }
        }
        let parts = out.iter().map(|factors| self.product(factors)).collect();
        let alpha = self.product(&alphas);
        Ok((parts, alpha))
    }
}

impl<'a> Lowering<'a> {
    fn new(graph: &'a ClipGraph, frame: Frame<'_>) -> Result<Self> {
        let mut cells = frame.cells.to_vec();
        cells.sort_by(|a, b| a.id.cmp(&b.id));
        let fixtures = Domain::new(cells.iter().map(|c| c.id.clone()).collect::<Vec<_>>())?;
        let places = graph.laser().map(|laser| Places::of(&laser, &cells));
        Ok(Lowering {
            graph,
            clip_duration: frame.clip_duration,
            cells,
            places,
            fixtures,
            nodes: BTreeMap::new(),
            clocks: HashMap::new(),
            values: HashMap::new(),
            heads: HashMap::new(),
        })
    }
}

pub(crate) const COORDINATE: &str = "x";

/// An editor reads it to mark where the heads fall on the coordinate.
pub(crate) fn lower_coordinate(
    graph: &ClipGraph,
    id: &str,
    frame: Frame<'_>,
) -> Result<Definition> {
    if !graph.nodes.contains_key(id) {
        return Err(Error(format!("{id}: no such node")));
    }
    let mut lowering = Lowering::new(graph, frame)?;
    let value = lowering.value(id)?;
    let signal = Output {
        value_type: ValueType::Signal(SignalType::ANY),
        rate: Rate::Frame,
    };
    let outputs = BTreeMap::from([(COORDINATE.to_string(), value.parts[0].clone())]);
    let types = outputs
        .keys()
        .map(|name| (name.clone(), signal.clone()))
        .collect();
    Ok(Definition {
        name: "Clip graph coordinate".into(),
        inputs: BTreeMap::new(),
        outputs: types,
        body: Body::Graph(Graph {
            nodes: lowering.nodes,
            outputs,
        }),
    })
}

struct Places {
    shape: crate::laser::Shape,
    index: Vec<usize>,
    count: Vec<usize>,
}

impl Places {
    fn of(laser: &super::LaserPoints, cells: &[Cell]) -> Self {
        let last = laser.count.saturating_sub(1);
        let mut places = Places {
            shape: laser.shape,
            index: Vec::with_capacity(cells.len()),
            count: Vec::with_capacity(cells.len()),
        };
        for cell in cells {
            let point = head_of(&cell.id).map_or(0, |i| i as usize).min(last);
            places.index.push(point);
            places.count.push(laser.count);
        }
        places
    }
}

pub(crate) fn lower(graph: &ClipGraph, frame: Frame<'_>) -> Result<Definition> {
    let mut lowering = Lowering::new(graph, frame)?;
    let (id, out) = graph
        .output()
        .ok_or_else(|| Error("graph: expected one output node; got none".into()))?;
    let id = id.to_string();
    let mut outputs = BTreeMap::new();
    let mut types = BTreeMap::from([(
        super::OUTPUT.to_string(),
        Output {
            value_type: ValueType::Lighting,
            rate: Rate::Frame,
        },
    )]);
    // The clip's opacity, for color and strobe: the compositor mixes the
    // clip with the light below by it.
    let mut alpha_port: Option<Binding> = None;
    let terminal = match out.kind {
        Kind::Color => {
            let color = lowering.triple(&id, "color", [1.; 3])?;
            let brightness = lowering.number(&id, "brightness", 1.)?;
            let alpha = lowering.number(&id, "alpha", 1.)?;
            let parts = (0..3)
                .map(|c| vec![component(&color, c), brightness.clone()])
                .collect();
            let (parts, alpha) = lowering.layer(parts, alpha, false)?;
            let out = lowering.kernel(
                Kernel::ColorOut,
                vec![
                    ("r", parts[0].clone()),
                    ("g", parts[1].clone()),
                    ("b", parts[2].clone()),
                    ("alpha", alpha.clone()),
                ],
            );
            alpha_port = Some(alpha);
            Some(("color", output(&out, "color")))
        }
        Kind::Strobe => {
            let hz = lowering.number(&id, "hz", 10.)?;
            let alpha = lowering.number(&id, "alpha", 1.)?;
            let (parts, alpha) = lowering.layer(vec![vec![hz]], alpha, false)?;
            let out = lowering.kernel(
                Kernel::StrobeOut,
                vec![("hz", parts[0].clone()), ("alpha", alpha.clone())],
            );
            alpha_port = Some(alpha);
            Some(("strobe", output(&out, "strobe")))
        }
        Kind::Aim => {
            let heads = lowering.heads_input(&id)?;
            if heads.mirrors.len() > AIM_MIRRORS {
                return Err(Error(format!(
                    "{id}.points: an aim reads at most {AIM_MIRRORS} stacked mirrors; got {}",
                    heads.mirrors.len()
                )));
            }
            let base = match out.setting("base") {
                Some("target") => 1.,
                _ => 0.,
            };
            let direction = lowering.optional_triple(&id, "direction")?;
            let faces_rig = direction.is_none();
            let direction = direction.unwrap_or_else(|| constant3(DEFAULT_DIRECTION));
            let target = lowering.triple(&id, "target", [0.; 3])?;
            let centre = lowering.triple(&id, "centre", [0.5; 3])?;
            let spread = lowering.number(&id, "spread", 0.)?;
            let twist = lowering.number(&id, "twist", 0.)?;
            let yaw = lowering.number(&id, "yaw", 0.)?;
            let pitch = lowering.number(&id, "pitch", 0.)?;
            let alpha = lowering.number(&id, "alpha", 1.)?;
            let mut parts: Vec<Vec<Lowered>> = (0..3)
                .map(|c| vec![component(&direction, c)])
                .chain((0..3).map(|c| vec![component(&target, c)]))
                .chain((0..3).map(|c| vec![component(&centre, c)]))
                .collect();
            parts.extend([vec![spread], vec![twist], vec![yaw], vec![pitch]]);
            let (parts, alpha) = lowering.layer(parts, alpha, true)?;
            let positions =
                lowering.field(lowering.cells.iter().flat_map(|c| c.uvz).collect(), 3)?;
            let homes = lowering.field(lowering.cells.iter().flat_map(|c| c.home).collect(), 3)?;
            let span = lowering.index_field(&heads.units.span)?;
            let mut ports = vec![
                ("dir_x", parts[0].clone()),
                ("dir_y", parts[1].clone()),
                ("dir_z", parts[2].clone()),
                ("point_x", parts[3].clone()),
                ("point_y", parts[4].clone()),
                ("point_z", parts[5].clone()),
                ("centre_x", parts[6].clone()),
                ("centre_y", parts[7].clone()),
                ("centre_z", parts[8].clone()),
                ("spread", parts[9].clone()),
                ("twist", parts[10].clone()),
                ("yaw", parts[11].clone()),
                ("pitch", parts[12].clone()),
                ("alpha", alpha),
                ("positions", positions),
                ("places", heads.unfolded.clone()),
                ("homes", homes),
                ("span", span),
                ("base", number(base)),
                ("faces_rig", number(if faces_rig { 1. } else { 0. })),
                ("mirrors", number(heads.mirrors.len() as f64)),
            ];
            let names: Vec<(String, String)> = (0..AIM_MIRRORS)
                .map(|m| (format!("fold{m}"), format!("normal{m}")))
                .collect();
            for (m, (fold, normal)) in names.iter().enumerate() {
                let (folded, plane) = heads
                    .mirrors
                    .get(m)
                    .map(|mirror| (mirror.folded.clone(), mirror.direction.clone()))
                    .unwrap_or_else(|| (number(0.), number(0.)));
                ports.push((fold.as_str(), folded));
                ports.push((normal.as_str(), plane));
            }
            let out = lowering.kernel(Kernel::AimOut, ports);
            outputs.insert(crate::aim::TURN_OUTPUT.to_string(), output(&out, "turn"));
            types.insert(
                crate::aim::TURN_OUTPUT.to_string(),
                Output {
                    value_type: ValueType::Signal(SignalType::new(
                        Unit::Number,
                        Channels::components(crate::aim::TURN_CHANNELS)?,
                    )),
                    rate: Rate::Frame,
                },
            );
            Some(("aim", output(&out, "aim")))
        }
        Kind::Laser => {
            let heads = lowering.heads_input(&id)?;
            if heads.mirrors.len() > AIM_MIRRORS {
                return Err(Error(format!(
                    "{id}.points: a laser reads at most {AIM_MIRRORS} stacked mirrors; got {}",
                    heads.mirrors.len()
                )));
            }
            let shape = crate::laser::Shape::from_setting(out.setting("shape"));
            let x = lowering.number(&id, "x", 0.)?;
            let y = lowering.number(&id, "y", 0.)?;
            let size = lowering.number(&id, "size", 1.)?;
            let rotation = lowering.number(&id, "rotation", 0.)?;
            let color = lowering.triple(&id, "color", [1.; 3])?;
            let brightness = lowering.number(&id, "brightness", 1.)?;
            let alpha = lowering.number(&id, "alpha", 1.)?;
            let parts = vec![
                vec![x],
                vec![y],
                vec![size],
                vec![rotation],
                vec![component(&color, 0), brightness.clone()],
                vec![component(&color, 1), brightness.clone()],
                vec![component(&color, 2), brightness],
            ];
            let (parts, alpha) = lowering.layer(parts, alpha, true)?;
            let places = lowering
                .places
                .as_ref()
                .expect("a laser clip places its points");
            let (index, count) = (places.index.clone(), places.count.clone());
            let mut ports: Vec<(String, Binding)> = vec![
                ("alpha".into(), alpha),
                ("index".into(), lowering.index_field(&index)?),
                ("count".into(), lowering.index_field(&count)?),
                ("shape".into(), number(shape.code())),
                ("mirrors".into(), number(heads.mirrors.len() as f64)),
                ("x".into(), parts[0].clone()),
                ("y".into(), parts[1].clone()),
                ("size".into(), parts[2].clone()),
                ("rotation".into(), parts[3].clone()),
                ("r".into(), parts[4].clone()),
                ("g".into(), parts[5].clone()),
                ("b".into(), parts[6].clone()),
            ];
            for m in 0..AIM_MIRRORS {
                let (folded, plane) = heads
                    .mirrors
                    .get(m)
                    .map(|mirror| (mirror.folded.clone(), mirror.direction.clone()))
                    .unwrap_or_else(|| (number(0.), number(0.)));
                ports.push((format!("fold{m}"), folded));
                ports.push((format!("normal{m}"), plane));
            }
            let kernel = lowering.kernel_named(Kernel::LaserOut, ports);
            outputs.insert(crate::laser::OUTPUT.to_string(), output(&kernel, "points"));
            types.insert(
                crate::laser::OUTPUT.to_string(),
                Output {
                    value_type: ValueType::Signal(SignalType::new(
                        Unit::Number,
                        Channels::components(crate::laser::POINT_CHANNELS)?,
                    )),
                    rate: Rate::Frame,
                },
            );
            None
        }
        kind => {
            return Err(Error(format!(
                "{id}: a {} node is not an output",
                kind.name()
            )))
        }
    };
    let mut ports: Vec<(&str, Binding)> = terminal.into_iter().collect();
    if let Some(alpha) = alpha_port {
        ports.push(("alpha", alpha));
    }
    let terminal_id = lowering.library_node("output", ports);
    outputs.insert(
        super::OUTPUT.to_string(),
        output(&terminal_id, super::OUTPUT),
    );
    Ok(Definition {
        name: "Clip graph".into(),
        inputs: BTreeMap::new(),
        outputs: types,
        body: Body::Graph(Graph {
            nodes: lowering.nodes,
            outputs,
        }),
    })
}
