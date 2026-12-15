mod check;
pub(crate) mod clock_table;
mod definitions;
pub mod grid;
mod heads;
pub(crate) mod kernels;
mod lower;
pub mod migrate;
mod random;
mod summary;

pub use check::{blend_modes, check, check_clip, is_control_name, is_reserved, MAX_ID};
pub use kernels::Kernel;
pub(crate) use lower::lower;
pub use random::sample_random;

pub const OUTPUT: &str = "lighting";
pub use definitions::{
    definition, definitions, Definition, Geometry, InputDef, InputType, Produces, SettingDef, Unit,
    MAX_ELEMENTS, MAX_STROBE_HZ,
};

use crate::{Curve, Error, Gradient, Result};
use serde::de::{self, Deserializer};
use serde::ser::{SerializeMap, Serializer};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const VERSION: u32 = 5;
pub const MAX_NODES: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Time,
    Space,
    Random,
    Audio,
    Control,
    Button,
    Curve,
    Mask,
    Math,
    Value,
    Mirror,
    Shuffle,
    Group,
    Split,
    Color,
    Aim,
    Strobe,
    Laser,
}

impl Kind {
    /// Every kind, in menu order.
    pub const ALL: [Kind; 18] = [
        Kind::Time,
        Kind::Space,
        Kind::Random,
        Kind::Audio,
        Kind::Control,
        Kind::Button,
        Kind::Curve,
        Kind::Mask,
        Kind::Math,
        Kind::Value,
        Kind::Mirror,
        Kind::Shuffle,
        Kind::Group,
        Kind::Split,
        Kind::Color,
        Kind::Aim,
        Kind::Strobe,
        Kind::Laser,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Kind::Time => "time",
            Kind::Space => "space",
            Kind::Random => "random",
            Kind::Audio => "audio",
            Kind::Control => "control",
            Kind::Button => "button",
            Kind::Curve => "curve",
            Kind::Mask => "mask",
            Kind::Math => "math",
            Kind::Value => "value",
            Kind::Mirror => "mirror",
            Kind::Shuffle => "shuffle",
            Kind::Group => "group",
            Kind::Split => "split",
            Kind::Color => "color",
            Kind::Aim => "aim",
            Kind::Strobe => "strobe",
            Kind::Laser => "laser",
        }
    }

    /// A
    /// `control` node is a fader to the person playing it.
    pub fn label(self) -> &'static str {
        match self {
            Kind::Time => "Time",
            Kind::Space => "Space",
            Kind::Random => "Random",
            Kind::Audio => "Audio",
            Kind::Control => "Fader",
            Kind::Button => "Button",
            Kind::Curve => "Curve",
            Kind::Mask => "Mask",
            Kind::Math => "Math",
            Kind::Value => "Value",
            Kind::Mirror => "Mirror",
            Kind::Shuffle => "Shuffle",
            Kind::Group => "Group",
            Kind::Split => "Split",
            Kind::Color => "Color",
            Kind::Aim => "Aim",
            Kind::Strobe => "Strobe",
            Kind::Laser => "Laser",
        }
    }

    pub fn is_output(self) -> bool {
        matches!(self, Kind::Color | Kind::Aim | Kind::Strobe | Kind::Laser)
    }

    /// A live kind's value comes from the host's
    /// [`crate::ControlSource`].
    pub fn is_live(self) -> bool {
        matches!(self, Kind::Control | Kind::Button)
    }

    /// A space or a random gives each point a value of its own, and so
    /// does everything it feeds, up to a shaper.
    pub fn varies_over_points(self) -> bool {
        matches!(self, Kind::Space | Kind::Random)
    }

    pub fn from_name(name: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|kind| kind.name() == name)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct LaserPoints {
    pub shape: crate::laser::Shape,
    pub draw: crate::laser::Draw,
    pub count: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClipGraph {
    pub version: u32,
    pub nodes: BTreeMap<String, Node>,
    /// Additional editor fields survive a read/edit/write by an older client.
    /// Executable changes still require a known graph version and node types.
    #[serde(flatten)]
    extensions: BTreeMap<String, serde_json::Value>,
}

impl Default for ClipGraph {
    fn default() -> Self {
        Self {
            version: VERSION,
            extensions: BTreeMap::new(),
            nodes: BTreeMap::new(),
        }
    }
}

/// An empty input is absent from `inputs`. A setting that is
/// absent reads as its default ([`Node::setting`]); writers still store
/// every setting ([`Node::new`] fills them).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(from = "RawNode")]
pub struct Node {
    pub kind: Kind,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub settings: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub inputs: BTreeMap<String, Input>,
    /// Where the editor drew the node's card: its top-left on the canvas, in
    /// points at zoom 1. Only the editor reads it; it places a node without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<[f64; 2]>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawNode {
    kind: Kind,
    #[serde(default)]
    settings: BTreeMap<String, String>,
    #[serde(default)]
    inputs: BTreeMap<String, Input>,
    #[serde(default)]
    at: Option<[f64; 2]>,
}

impl From<RawNode> for Node {
    fn from(raw: RawNode) -> Self {
        let definition = definition(raw.kind);
        let inputs = raw
            .inputs
            .into_iter()
            .map(|(name, input)| {
                let def = definition.input(&name);
                let input = match (def.map(|def| def.ty), input) {
                    (Some(InputType::Color), Input::Vector(rgb)) => Input::Color(rgb),
                    (Some(InputType::Values), Input::Vector(items)) => {
                        Input::List(items.into_iter().map(Input::Number).collect())
                    }
                    (_, input) => input,
                };
                (name, input)
            })
            .collect();
        Node {
            kind: raw.kind,
            settings: raw.settings,
            inputs,
            at: raw.at,
        }
    }
}

impl Node {
    pub fn new(kind: Kind) -> Self {
        Node {
            kind,
            settings: definition(kind)
                .settings
                .iter()
                .map(|(name, setting)| (name.to_string(), setting.default.to_string()))
                .collect(),
            inputs: BTreeMap::new(),
            at: None,
        }
    }

    pub fn with_input(mut self, name: &str, input: impl Into<Input>) -> Self {
        self.inputs.insert(name.into(), input.into());
        self
    }

    /// Setting `space.kind` also sets `wrap` to that kind's
    /// default, so a caller that wants another wrap sets it after the kind.
    pub fn with_setting(mut self, name: &str, value: &str) -> Self {
        self.settings.insert(name.into(), value.into());
        if self.kind == Kind::Space && name == "kind" {
            let wrap = if value == "angle" { "yes" } else { "no" };
            self.settings.insert("wrap".into(), wrap.into());
        }
        self
    }

    pub fn setting(&self, name: &str) -> Option<&str> {
        if let Some(value) = self.settings.get(name) {
            return Some(value);
        }
        if self.kind == Kind::Space && name == "wrap" {
            return Some(if self.setting("kind") == Some("angle") {
                "yes"
            } else {
                "no"
            });
        }
        definition(self.kind)
            .setting(name)
            .map(|setting| setting.default)
    }

    pub fn label(&self) -> &'static str {
        if self.is_live_color() {
            "Live color"
        } else {
            self.kind.label()
        }
    }

    pub fn is_live_color(&self) -> bool {
        self.kind == Kind::Control && self.setting("kind") == Some("color")
    }

    pub fn produces(&self) -> Produces {
        if self.is_live_color() {
            Produces::Value
        } else {
            definition(self.kind).output
        }
    }

    pub fn press(&self) -> Option<crate::press::Press> {
        use crate::press::{Adsr, Press, PressMode, Shape, Start, TimeUnit};
        if self.kind != Kind::Button {
            return None;
        }
        let plain = Adsr::default();
        let length = |name: &str, default: f64| {
            self.setting(name)
                .and_then(|value| value.parse::<f64>().ok())
                .filter(|value| value.is_finite() && *value >= 0.)
                .unwrap_or(default)
        };
        Some(Press {
            mode: match self.setting("mode") {
                Some("toggle") => PressMode::Toggle,
                _ => PressMode::Flash,
            },
            start: match self.setting("start") {
                Some("beat") => Start::Beat,
                Some("bar") => Start::Bar,
                _ => Start::Now,
            },
            envelope: Adsr {
                attack: length("attack", plain.attack),
                decay: length("decay", plain.decay),
                sustain: length("sustain", plain.sustain).min(1.),
                release: length("release", plain.release),
                unit: match self.setting("unit") {
                    Some("seconds") => TimeUnit::Seconds,
                    _ => TimeUnit::Beats,
                },
                shape: match self.setting("shape") {
                    Some("linear") => Shape::Linear,
                    Some("punchy") => Shape::Punchy,
                    Some("snap") => Shape::Snap,
                    _ => Shape::Smooth,
                },
            },
        })
    }

    pub fn wires(&self) -> impl Iterator<Item = (&str, &str)> {
        self.inputs
            .iter()
            .flat_map(|(name, input)| input.sources().map(move |source| (name.as_str(), source)))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Input {
    Number(f64),
    Vector([f64; 3]),
    Color([f64; 3]),
    Points(Curve<f64>),
    Gradient(Gradient),
    Wire(String),
    List(Vec<Input>),
}

impl Input {
    pub fn wire(node: impl Into<String>) -> Self {
        Input::Wire(node.into())
    }
    pub fn source(&self) -> Option<&str> {
        match self {
            Input::Wire(source) => Some(source),
            _ => None,
        }
    }
    pub fn sources(&self) -> impl Iterator<Item = &str> {
        let items: &[Input] = match self {
            Input::List(items) => items,
            one => std::slice::from_ref(one),
        };
        items.iter().filter_map(Input::source)
    }
}

impl From<f64> for Input {
    fn from(value: f64) -> Self {
        Input::Number(value)
    }
}
impl From<Curve<f64>> for Input {
    fn from(points: Curve<f64>) -> Self {
        Input::Points(points)
    }
}
impl From<Gradient> for Input {
    fn from(gradient: Gradient) -> Self {
        Input::Gradient(gradient)
    }
}

impl Serialize for Input {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        match self {
            Input::Number(value) => value.serialize(serializer),
            Input::Vector(value) | Input::Color(value) => value.serialize(serializer),
            Input::Points(points) => points.serialize(serializer),
            Input::Gradient(gradient) => gradient.serialize(serializer),
            Input::Wire(node) => {
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry("node", node)?;
                map.end()
            }
            Input::List(items) => items.serialize(serializer),
        }
    }
}

const INPUT_SHAPES: &str = r#"a number, [u, v, z], [r, g, b], {"points": [[0, 0], [1, 1]]}, {"stops": [{"t": 0, "color": [0, 0, 0]}]}, {"node": "time1"} or a list such as [{"node": "curve1"}, 0.5]"#;

impl<'de> Deserialize<'de> for Input {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        use serde_json::Value as Json;
        let json = Json::deserialize(deserializer)?;
        let wrong = || de::Error::custom(format!("an input is {INPUT_SHAPES}; got {json}"));
        match &json {
            Json::Number(number) => number.as_f64().map(Input::Number).ok_or_else(wrong),
            Json::Array(items) => {
                let numbers: Vec<f64> = items.iter().filter_map(Json::as_f64).collect();
                if let Ok(triple) = <[f64; 3]>::try_from(numbers) {
                    if items.len() == 3 {
                        return Ok(Input::Vector(triple));
                    }
                }
                items
                    .iter()
                    .map(|item| match item {
                        Json::Number(_) | Json::Object(_) => {
                            match Input::deserialize(item).map_err(de::Error::custom)? {
                                item @ (Input::Number(_) | Input::Wire(_)) => Ok(item),
                                _ => Err(wrong_list(&json)),
                            }
                        }
                        _ => Err(wrong_list(&json)),
                    })
                    .collect::<std::result::Result<_, _>>()
                    .map(Input::List)
            }
            Json::Object(map) if map.contains_key("node") => match (map.len(), &map["node"]) {
                (1, Json::String(node)) => Ok(Input::Wire(node.clone())),
                _ => Err(de::Error::custom(format!(
                    r#"a wire is {{"node": "time1"}} and nothing else; got {json}"#
                ))),
            },
            Json::Object(map) if map.contains_key("points") => serde_json::from_value(json.clone())
                .map(Input::Points)
                .map_err(de::Error::custom),
            Json::Object(map) if map.contains_key("stops") => serde_json::from_value(json.clone())
                .map(Input::Gradient)
                .map_err(de::Error::custom),
            _ => Err(wrong()),
        }
    }
}

fn wrong_list<E: de::Error>(json: &serde_json::Value) -> E {
    E::custom(format!(
        r#"a list holds numbers and wires, such as [{{"node": "curve1"}}, 0.5]; a vector or a color has three numbers, such as [0, 0.766, -0.643]; got {json}"#
    ))
}

impl ClipGraph {
    /// This reader can carry opaque fields, but format 6 peers cannot read
    /// new ones. Only the exact fields already stored on this row may pass.
    pub fn check_editor_fields(&self, stored: Option<&Self>) -> std::result::Result<(), String> {
        if stored.map_or(self.extensions.is_empty(), |old| {
            self.extensions == old.extensions
        }) {
            Ok(())
        } else {
            Err("Editing graph extension fields requires a newer sync format".into())
        }
    }

    pub fn new(nodes: impl IntoIterator<Item = (String, Node)>) -> Self {
        Self {
            version: VERSION,
            extensions: BTreeMap::new(),
            nodes: nodes.into_iter().collect(),
        }
    }

    /// Only the JSON shape is checked here; [`check`] does
    /// the rest.
    pub fn from_json(json: &str) -> Result<Self> {
        serde_json::from_str(json).map_err(|error| Error(format!("graph: {error}")))
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("a clip graph serializes")
    }

    /// The type check of spec section 3.1, rules 1–5.
    pub fn check(&self) -> Result<()> {
        check(self)
    }

    pub fn output(&self) -> Option<(&str, &Node)> {
        self.nodes
            .iter()
            .find(|(_, node)| node.kind.is_output())
            .map(|(id, node)| (id.as_str(), node))
    }

    /// What a performer can play on this graph, in node order: each fader,
    /// live color and button node, by node id. A Perform pattern's cell
    /// shows one of each, and a live input's place here says where its
    /// values sit among those its kernels read ([`LiveInputKind::width`]).
    pub fn live_inputs(&self) -> Vec<LiveInput> {
        self.nodes
            .iter()
            .filter_map(|(id, node)| {
                let kind = match node.kind {
                    Kind::Control if node.is_live_color() => LiveInputKind::Color,
                    Kind::Control => LiveInputKind::Fader,
                    Kind::Button => LiveInputKind::Button(node.press()?),
                    _ => return None,
                };
                Some(LiveInput {
                    node: id.clone(),
                    name: node.setting("name").unwrap_or(id).to_owned(),
                    kind,
                })
            })
            .collect()
    }

    /// The graph's pad turns a Perform pattern on and off.
    pub fn pad(&self) -> Option<LiveInput> {
        let feeding = self.into_alpha(true);
        self.live_inputs().into_iter().find(|input| {
            matches!(input.kind, LiveInputKind::Button(_)) && feeding.contains(input.node.as_str())
        })
    }

    /// A pad that only a press clock
    /// reads starts events instead, which play out after it is let go.
    pub fn pad_gates(&self) -> bool {
        self.pad()
            .is_some_and(|pad| self.into_alpha(false).contains(pad.node.as_str()))
    }

    fn into_alpha(&self, presses: bool) -> std::collections::BTreeSet<&str> {
        let mut feeding = std::collections::BTreeSet::new();
        let Some((_, output)) = self.output() else {
            return feeding;
        };
        let mut wires: Vec<&str> = output
            .inputs
            .get("alpha")
            .into_iter()
            .flat_map(Input::sources)
            .collect();
        while let Some(id) = wires.pop() {
            if feeding.insert(id) {
                if let Some(node) = self.nodes.get(id) {
                    wires.extend(
                        node.wires()
                            .filter(|(input, _)| presses || *input != "on")
                            .map(|(_, source)| source),
                    );
                }
            }
        }
        feeding
    }

    #[must_use]
    pub fn with_pad(mut self) -> Self {
        let Some(output) = self.output().map(|(id, _)| id.to_owned()) else {
            return self;
        };
        if self.pad().is_some() {
            return self;
        }
        let button = self.next_id(Kind::Button);
        self.nodes.insert(
            button.clone(),
            Node::new(Kind::Button)
                .with_setting("name", "pad")
                .with_setting("mode", "toggle")
                .with_setting("start", "beat"),
        );
        let curve = self.next_id(Kind::Curve);
        self.nodes.insert(
            curve.clone(),
            Node::new(Kind::Curve).with_input("x", Input::wire(button)),
        );
        let held = self
            .nodes
            .get_mut(&output)
            .and_then(|node| node.inputs.remove("alpha"));
        let alpha = match held {
            None => Input::wire(curve),
            Some(held) => {
                let math = self.next_id(Kind::Math);
                self.nodes.insert(
                    math.clone(),
                    Node::new(Kind::Math)
                        .with_input("values", Input::List(vec![Input::wire(curve), held])),
                );
                Input::wire(math)
            }
        };
        if let Some(node) = self.nodes.get_mut(&output) {
            node.inputs.insert("alpha".into(), alpha);
        }
        self
    }

    /// In a score, these are the venue controls the graph reads.
    pub fn controls(&self) -> Vec<&str> {
        let mut names: Vec<&str> = self
            .nodes
            .values()
            .filter(|node| node.kind.is_live())
            .filter_map(|node| node.setting("name"))
            .collect();
        names.sort_unstable();
        names.dedup();
        names
    }

    pub fn output_kind(&self) -> Option<Kind> {
        self.output().map(|(_, node)| node.kind)
    }

    /// A host needs a laser graph's point layout to lay out the clip's
    /// points before preparing the graph.
    pub fn laser(&self) -> Option<LaserPoints> {
        let (_, node) = self.output().filter(|(_, node)| node.kind == Kind::Laser)?;
        let shape = crate::laser::Shape::from_setting(node.setting("shape"));
        let draw = crate::laser::Draw::from_setting(node.setting("draw"));
        let count = match node.inputs.get("count").map(|i| self.resolve(i)) {
            Some(Input::Number(value)) => (*value as usize).clamp(1, MAX_ELEMENTS),
            _ => crate::laser::DEFAULT_COUNT,
        };
        Some(LaserPoints { shape, draw, count })
    }

    pub fn next_id(&self, kind: Kind) -> String {
        (1..)
            .map(|n| format!("{}{n}", kind.name()))
            .find(|id| !self.nodes.contains_key(id))
            .expect("a free id")
    }

    /// An editor reads this to mark the heads along a
    /// curve's x.
    pub fn coordinate_at_heads(
        &self,
        id: &str,
        frame: crate::Frame<'_>,
    ) -> Result<Vec<Option<f64>>> {
        frame.validate()?;
        self.check()?;
        let root = lower::lower_coordinate(self, id, frame)?;
        let prepared = crate::PreparedGraph::lowered(
            &crate::standard_library(),
            &root,
            frame,
            self.live_inputs(),
        )?;
        let out = prepared.evaluate_batch(&[frame.beat])?;
        let x = out[lower::COORDINATE]
            .signal()
            .ok_or_else(|| Error("a coordinate gives a value per head".into()))?;
        // A per-head signal lists its heads; a broadcast one has one row.
        Ok(frame
            .cells
            .iter()
            .map(|cell| {
                let n = x
                    .fixtures()
                    .map_or(Some(0), |ids| ids.iter().position(|f| f == &cell.id))?;
                Some(x.values()[[n, 0, 0]])
            })
            .collect())
    }

    pub fn value_kind(&self, id: &str) -> Option<&'static str> {
        fn kind(graph: &ClipGraph, id: &str, depth: usize) -> Option<&'static str> {
            let node = graph.nodes.get(id)?;
            match node.kind {
                Kind::Control if node.is_live_color() => Some("color"),
                Kind::Curve => Some(match node.setting("kind") {
                    Some("vector") => "vector",
                    Some("color") => "color",
                    _ => "number",
                }),
                Kind::Mask => Some("number"),
                Kind::Math if depth < MAX_NODES => {
                    let rank = |k: &str| ["number", "vector", "color"].iter().position(|n| *n == k);
                    let widest = node
                        .inputs
                        .get("values")
                        .into_iter()
                        .flat_map(Input::sources)
                        .filter_map(|source| kind(graph, source, depth + 1))
                        .max_by_key(|k| rank(k));
                    Some(widest.unwrap_or("number"))
                }
                Kind::Value => Some(graph.asked(id).first().map(|(_, _, kind)| *kind).unwrap_or(
                    match node.inputs.get("value") {
                        Some(Input::Vector(_)) => "vector",
                        Some(Input::Color(_)) => "color",
                        _ => "number",
                    },
                )),
                _ => None,
            }
        }
        kind(self, id, 0)
    }

    /// A math node's values ask
    /// nothing, since a number and a vector both go into a product.
    pub fn asked(&self, value: &str) -> Vec<(&str, &str, &'static str)> {
        let mut asked = Vec::new();
        for id in self.ids_in_order() {
            let node = &self.nodes[id];
            for (input, source) in node.wires() {
                if source != value {
                    continue;
                }
                let Some(def) = definition(node.kind).input(input) else {
                    continue;
                };
                let kind = match def.ty {
                    InputType::Number => "number",
                    InputType::Vector => "vector",
                    InputType::Color => "color",
                    InputType::Bound => match node.kind {
                        Kind::Mask => "number",
                        _ => match node.setting("kind") {
                            Some("vector") => "vector",
                            _ => "number",
                        },
                    },
                    _ => continue,
                };
                asked.push((id, input, kind));
            }
        }
        asked
    }

    pub fn resolve<'a>(&'a self, input: &'a Input) -> &'a Input {
        match input {
            Input::Wire(source) => match self.nodes.get(source) {
                Some(node) if node.kind == Kind::Value => node.inputs.get("value").unwrap_or(input),
                _ => input,
            },
            other => other,
        }
    }

    pub fn clock_key(&self, id: &str) -> Option<String> {
        let node = self.nodes.get(id).filter(|node| node.kind == Kind::Time)?;
        let duration = node.inputs.get("duration");
        if let Some(button) = node.inputs.get("on") {
            let life = duration.map_or_else(|| "next".into(), |d| self.input_key(d));
            return Some(format!("on{}/{life}", self.input_key(button)));
        }
        let every = node.inputs.get("every")?;
        Some(format!(
            "{}/{}",
            self.input_key(every),
            self.input_key(duration.unwrap_or(every))
        ))
    }

    /// A time node whose events each last until the
    /// next (an every alone, or presses with no duration) has one live event
    /// at a time, so a wire that follows it carries no event axis and meets
    /// any other clock freely.
    pub fn overlaps(&self, id: &str) -> bool {
        if self.clock_key(id).is_none() {
            return false;
        }
        let node = &self.nodes[id];
        match (node.inputs.get("duration"), node.inputs.get("every")) {
            (None, _) => false,
            (Some(duration), Some(every)) if !node.inputs.contains_key("on") => {
                self.input_key(duration) != self.input_key(every)
            }
            (Some(_), _) => true,
        }
    }

    /// A value node's value counts as
    /// itself, so equal numbers make one key.
    fn input_key(&self, input: &Input) -> String {
        match self.resolve(input) {
            Input::Number(value) => format!("{value:?}"),
            Input::Wire(source) => format!("@{source}"),
            other => format!("{other:?}"),
        }
    }

    pub(crate) fn clock_name(&self, key: &str) -> String {
        self.ids_in_order()
            .into_iter()
            .find(|id| self.clock_key(id).as_deref() == Some(key))
            .unwrap_or(key)
            .to_string()
    }

    pub fn ids_in_order(&self) -> Vec<&str> {
        let mut ids: Vec<&str> = self.nodes.keys().map(String::as_str).collect();
        ids.sort_by_key(|id| {
            let split = id.find(|c: char| c.is_ascii_digit()).unwrap_or(id.len());
            let (prefix, number) = id.split_at(split);
            (prefix, number.parse::<u64>().unwrap_or(u64::MAX), *id)
        });
        ids
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct LiveInput {
    /// The node's id, which names its value for its pattern and so keeps a
    /// binding through a rename.
    pub node: String,
    pub name: String,
    pub kind: LiveInputKind,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LiveInputKind {
    Fader,
    /// A live color: linear Rec. 2020 rgb, each channel 0–1.
    Color,
    Button(crate::press::Press),
}

impl LiveInputKind {
    pub fn width(self) -> usize {
        match self {
            LiveInputKind::Color => 3,
            LiveInputKind::Fader | LiveInputKind::Button(_) => 1,
        }
    }
}
