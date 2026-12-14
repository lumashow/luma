//! One definition per node kind (spec section 2).
//! The UI, Python and the checker all read these.
use super::{Input, Kind};
use serde::ser::{SerializeMap, SerializeStruct, Serializer};
use serde::Serialize;

pub const MAX_ELEMENTS: usize = 64;
pub const MAX_STROBE_HZ: f64 = 20.;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum InputType {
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
    Bound,
    Constant,
}

impl InputType {
    pub fn is_wire_only(self) -> bool {
        matches!(
            self,
            InputType::Points | InputType::Time | InputType::Button | InputType::Coordinate
        )
    }
    pub fn is_value_only(self) -> bool {
        matches!(
            self,
            InputType::Shape | InputType::Gradient | InputType::Constant
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Unit {
    Share,
    Beats,
    Degrees,
    Metres,
    Hz,
    Uvz,
    Rgb,
    Points,
}

impl Unit {
    pub fn name(self) -> &'static str {
        match self {
            Unit::Share => "share",
            Unit::Beats => "beats",
            Unit::Degrees => "degrees",
            Unit::Metres => "metres",
            Unit::Hz => "hz",
            Unit::Uvz => "uvz",
            Unit::Rgb => "rgb",
            Unit::Points => "points",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Geometry {
    /// A direction on the stage, `(u, v, z)` with no unit: only its way
    /// counts, never its length.
    Direction,
    /// A selection number: one place along the node's own direction or
    /// ruler, 0–1 of the selection before any fold (per span after a
    /// split).
    Number,
    /// A selection point: `(u, v, z)`, each 0–1 of the selection's box
    /// before any fold (per span after a split); (0.5, 0.5, 0.5) is the
    /// middle.
    Point,
}

impl Geometry {
    pub fn refuse(self, value: [f64; 3]) -> Option<&'static str> {
        match self {
            Geometry::Direction if value.iter().all(|c| *c == 0.) => {
                Some("a direction that is not zero")
            }
            Geometry::Point if value.iter().any(|c| !(0. ..=1.).contains(c)) => {
                Some("a point in the selection with each of u, v and z 0–1")
            }
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Produces {
    Points,
    Coordinate,
    Value,
    Output,
}

#[derive(Clone, Debug, PartialEq)]
pub struct InputDef {
    pub ty: InputType,
    pub unit: Option<Unit>,
    pub default: Option<Input>,
    pub range: Option<[Option<f64>; 2]>,
    pub above_min: bool,
    pub geometry: Option<Geometry>,
    pub time_only: bool,
    /// The input sets a clock's period. A wire that follows events gives
    /// it the newest event's value, so the clock's events stay its own.
    pub clock: bool,
    /// The input takes a whole number and no wire: it shapes the clip's
    /// heads, which are fixed for the whole clip.
    pub fixed: bool,
    pub example: &'static str,
}

impl InputDef {
    fn new(ty: InputType, unit: Option<Unit>, example: &'static str) -> Self {
        InputDef {
            ty,
            unit,
            default: None,
            range: None,
            above_min: false,
            geometry: None,
            time_only: false,
            clock: false,
            fixed: false,
            example,
        }
    }
    fn range(mut self, min: f64, max: f64) -> Self {
        self.range = Some([Some(min), Some(max)]);
        self
    }
    fn above(mut self, min: f64) -> Self {
        self.range = Some([Some(min), None]);
        self.above_min = true;
        self
    }
    fn at_least(mut self, min: f64) -> Self {
        self.range = Some([Some(min), None]);
        self
    }
    fn direction(example: &'static str) -> Self {
        InputDef {
            geometry: Some(Geometry::Direction),
            ..InputDef::new(InputType::Vector, Some(Unit::Uvz), example)
        }
    }
    fn selection_number(example: &'static str) -> Self {
        InputDef {
            geometry: Some(Geometry::Number),
            ..InputDef::new(InputType::Number, Some(Unit::Share), example).range(0., 1.)
        }
    }
    fn selection_point(example: &'static str) -> Self {
        InputDef {
            geometry: Some(Geometry::Point),
            ..InputDef::new(InputType::Vector, Some(Unit::Share), example).range(0., 1.)
        }
    }
    pub fn is_direction(&self) -> bool {
        self.geometry == Some(Geometry::Direction)
    }
    fn time_only(mut self) -> Self {
        self.time_only = true;
        self
    }
    fn clock(mut self) -> Self {
        self.clock = true;
        self
    }
    fn fixed(mut self) -> Self {
        self.fixed = true;
        self
    }

    pub fn in_range(&self, value: f64) -> bool {
        let Some([min, max]) = self.range else {
            return true;
        };
        let above = match min {
            Some(min) if self.above_min => value > min,
            Some(min) => value >= min,
            None => true,
        };
        above && max.is_none_or(|max| value <= max)
    }
}

impl Serialize for InputDef {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_struct("InputDef", 8)?;
        map.serialize_field("type", &self.ty)?;
        if self.unit.is_some() {
            map.serialize_field("unit", &self.unit)?;
        }
        map.serialize_field("default", &self.default)?;
        if matches!(self.ty, InputType::Number) || self.range.is_some() {
            map.serialize_field("range", &self.range)?;
        }
        if self.above_min {
            map.serialize_field("above_min", &true)?;
        }
        if let Some(geometry) = self.geometry {
            map.serialize_field("geometry", &geometry)?;
        }
        if self.time_only {
            map.serialize_field("axes", &["T"])?;
        }
        if self.fixed {
            map.serialize_field("fixed", &true)?;
        }
        map.end()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SettingDef {
    pub options: &'static [&'static str],
    pub default: &'static str,
}

/// Inputs and settings are in display order.
#[derive(Clone, Debug, PartialEq)]
pub struct Definition {
    pub kind: Kind,
    pub output: Produces,
    pub inputs: Vec<(&'static str, InputDef)>,
    pub settings: Vec<(&'static str, SettingDef)>,
}

impl Definition {
    pub fn input(&self, name: &str) -> Option<&InputDef> {
        self.inputs
            .iter()
            .find(|(known, _)| *known == name)
            .map(|(_, def)| def)
    }
    pub fn setting(&self, name: &str) -> Option<&SettingDef> {
        self.settings
            .iter()
            .find(|(known, _)| *known == name)
            .map(|(_, def)| def)
    }
}

struct Ordered<'a, T>(&'a [(&'static str, T)]);
impl<T: Serialize> Serialize for Ordered<'_, T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for (name, value) in self.0 {
            map.serialize_entry(name, value)?;
        }
        map.end()
    }
}

impl Serialize for Definition {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_struct("Definition", 4)?;
        map.serialize_field("kind", &self.kind)?;
        map.serialize_field("output", &self.output)?;
        map.serialize_field("inputs", &Ordered(&self.inputs))?;
        map.serialize_field("settings", &Ordered(&self.settings))?;
        map.end()
    }
}

pub fn definitions() -> &'static [Definition] {
    static DEFINITIONS: std::sync::OnceLock<Vec<Definition>> = std::sync::OnceLock::new();
    DEFINITIONS.get_or_init(|| Kind::ALL.into_iter().map(build).collect())
}

pub fn definition(kind: Kind) -> &'static Definition {
    definitions()
        .iter()
        .find(|definition| definition.kind == kind)
        .expect("every kind has a definition")
}

fn build(kind: Kind) -> Definition {
    use InputType as T;
    let number = |unit, example| InputDef::new(T::Number, Some(unit), example);
    let vector = |unit, example| InputDef::new(T::Vector, Some(unit), example);
    let wire = |ty, example| InputDef::new(ty, None, example);
    let share = |example| number(Unit::Share, example).range(0., 1.);
    let points = || ("points", wire(T::Points, "group()"));
    let any = |default| SettingDef {
        options: &[],
        default,
    };
    let (output, inputs, settings): (Produces, Vec<(&'static str, InputDef)>, Vec<_>) = match kind {
        Kind::Color => (
            Produces::Output,
            vec![
                (
                    "color",
                    InputDef::new(T::Color, Some(Unit::Rgb), "(1, 1, 1)").range(0., 1.),
                ),
                ("brightness", share("1")),
                ("alpha", share("1")),
            ],
            vec![],
        ),
        Kind::Aim => (
            Produces::Output,
            vec![
                points(),
                ("direction", InputDef::direction("(0, 0.766, -0.643)")),
                (
                    "centre",
                    InputDef::selection_point("(0.5, 0.5, 0.5)").time_only(),
                ),
                ("target", vector(Unit::Metres, "(0, 3, 0)")),
                ("spread", number(Unit::Degrees, "30").range(-180., 180.)),
                ("twist", number(Unit::Degrees, "20").range(-180., 180.)),
                ("yaw", number(Unit::Degrees, "0").range(-180., 180.)),
                ("pitch", number(Unit::Degrees, "0").range(-180., 180.)),
                ("alpha", share("1")),
            ],
            vec![(
                "base",
                SettingDef {
                    options: &["direction", "target"],
                    default: "direction",
                },
            )],
        ),
        Kind::Strobe => (
            Produces::Output,
            vec![
                ("hz", number(Unit::Hz, "10").range(0., MAX_STROBE_HZ)),
                ("alpha", share("1")),
            ],
            vec![],
        ),
        Kind::Laser => (
            Produces::Output,
            vec![
                points(),
                (
                    "count",
                    number(Unit::Points, "16")
                        .range(1., MAX_ELEMENTS as f64)
                        .fixed(),
                ),
                ("x", number(Unit::Share, "0").range(-1., 1.)),
                ("y", number(Unit::Share, "0").range(-1., 1.)),
                ("size", share("1")),
                ("rotation", number(Unit::Degrees, "0").range(-180., 180.)),
                (
                    "color",
                    InputDef::new(T::Color, Some(Unit::Rgb), "(1, 1, 1)").range(0., 1.),
                ),
                ("brightness", share("1")),
                ("alpha", share("1")),
            ],
            vec![
                (
                    "shape",
                    SettingDef {
                        options: &["line", "ring", "grid"],
                        default: "line",
                    },
                ),
                (
                    "draw",
                    SettingDef {
                        options: &["beams", "line", "loop"],
                        default: "beams",
                    },
                ),
            ],
        ),
        Kind::Time => (
            Produces::Coordinate,
            vec![
                ("every", number(Unit::Beats, "1").above(0.).clock()),
                ("duration", number(Unit::Beats, "2").above(0.).clock()),
                ("delay", number(Unit::Beats, "0.5")),
                ("phase", number(Unit::Degrees, "90")),
                ("on", wire(T::Button, "button(\"hit\")")),
            ],
            vec![],
        ),
        Kind::Space => (
            Produces::Coordinate,
            vec![
                points(),
                ("direction", InputDef::direction("(1, 0, 0)").time_only()),
                (
                    "centre",
                    InputDef::selection_point("(0.3, 0.5, 0.5)").time_only(),
                ),
                ("at", InputDef::selection_number("0.5")),
                ("shift", number(Unit::Share, "0.25")),
                ("scale", number(Unit::Share, "0.5").at_least(0.)),
                ("every", number(Unit::Points, "2").at_least(1.).fixed()),
            ],
            vec![
                (
                    "kind",
                    SettingDef {
                        options: &["line", "order", "radial", "angle"],
                        default: "line",
                    },
                ),
                (
                    "wrap",
                    SettingDef {
                        options: &["no", "yes"],
                        default: "no",
                    },
                ),
            ],
        ),
        Kind::Random => (
            Produces::Coordinate,
            vec![
                points(),
                ("time", wire(T::Time, "time(every=4)")),
                ("glide", share("0.5")),
                ("scale", number(Unit::Share, "0").at_least(0.)),
                ("contrast", share("0")),
            ],
            vec![],
        ),
        Kind::Audio => (
            Produces::Coordinate,
            vec![
                (
                    "low_hz",
                    number(Unit::Hz, "60").range(20., 20000.).time_only(),
                ),
                (
                    "high_hz",
                    number(Unit::Hz, "300").range(20., 20000.).time_only(),
                ),
            ],
            vec![],
        ),
        Kind::Control => (
            Produces::Coordinate,
            vec![],
            vec![
                (
                    "name",
                    SettingDef {
                        options: &[],
                        default: "fader",
                    },
                ),
                (
                    "kind",
                    SettingDef {
                        options: &["number", "color"],
                        default: "number",
                    },
                ),
            ],
        ),
        Kind::Button => (
            Produces::Coordinate,
            vec![],
            vec![
                (
                    "name",
                    SettingDef {
                        options: &[],
                        default: "button",
                    },
                ),
                (
                    "mode",
                    SettingDef {
                        options: &["flash", "toggle"],
                        default: "flash",
                    },
                ),
                (
                    "start",
                    SettingDef {
                        options: &["now", "beat", "bar"],
                        default: "now",
                    },
                ),
                ("attack", any("0")),
                ("decay", any("0")),
                ("sustain", any("1")),
                ("release", any("0")),
                (
                    "unit",
                    SettingDef {
                        options: &["beats", "seconds"],
                        default: "beats",
                    },
                ),
                (
                    "shape",
                    SettingDef {
                        options: &["smooth", "linear", "punchy", "snap"],
                        default: "smooth",
                    },
                ),
            ],
        ),
        Kind::Math => (
            Produces::Value,
            vec![("values", wire(T::Values, "[curve1, curve2]"))],
            vec![(
                "op",
                SettingDef {
                    options: &["*", "+", "-", "max", "min"],
                    default: "*",
                },
            )],
        ),
        Kind::Value => (
            Produces::Value,
            vec![("value", wire(T::Constant, "0.5"))],
            vec![],
        ),
        Kind::Curve => (
            Produces::Value,
            vec![
                ("x", wire(T::Coordinate, "time()")),
                ("shape", wire(T::Shape, "\"Ramp up\"")),
                ("low", wire(T::Bound, "0")),
                ("high", wire(T::Bound, "1")),
                ("gradient", wire(T::Gradient, "\"Rainbow\"")),
            ],
            vec![(
                "kind",
                SettingDef {
                    options: &["number", "vector", "color"],
                    default: "number",
                },
            )],
        ),
        Kind::Mask => (
            Produces::Value,
            vec![
                ("x", wire(T::Coordinate, "space()")),
                ("start", number(Unit::Share, "0")),
                ("end", number(Unit::Share, "0.5")),
                ("soft", number(Unit::Share, "0.1").range(0., 0.5)),
                ("low", wire(T::Bound, "0")),
                ("high", wire(T::Bound, "1")),
            ],
            vec![],
        ),
        Kind::Mirror => (
            Produces::Points,
            vec![
                points(),
                ("direction", InputDef::direction("(1, 0, 0)").time_only()),
                ("at", InputDef::selection_number("0.5").time_only()),
            ],
            vec![],
        ),
        Kind::Shuffle => (
            Produces::Points,
            vec![points(), ("time", wire(T::Time, "time(every=1)"))],
            vec![],
        ),
        Kind::Group => (
            Produces::Points,
            vec![
                ("points", wire(T::Points, "split()")),
                ("size", number(Unit::Points, "2").at_least(1.).time_only()),
            ],
            vec![],
        ),
        Kind::Split => (
            Produces::Points,
            vec![("points", wire(T::Points, "mirror()"))],
            vec![(
                "by",
                SettingDef {
                    options: &["fixture", "group"],
                    default: "fixture",
                },
            )],
        ),
    };
    Definition {
        kind,
        output,
        inputs,
        settings,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_geometric_input_uses_a_shared_kind() {
        for definition in definitions() {
            for (name, def) in &definition.inputs {
                let label = format!("{}.{name}", definition.kind.name());
                if (definition.kind, *name) == (Kind::Aim, "target") {
                    assert_eq!(def.unit, Some(Unit::Metres), "{label}");
                    assert_eq!(def.geometry, None, "{label}");
                    continue;
                }
                if def.ty == InputType::Vector {
                    assert!(
                        def.geometry.is_some(),
                        "{label} is a vector of no shared kind"
                    );
                }
                let expected = match *name {
                    "direction" => Some(Geometry::Direction),
                    "at" => Some(Geometry::Number),
                    "centre" => Some(Geometry::Point),
                    "normal" | "center" | "offset" | "origin" => {
                        panic!("{label}: use direction, at or centre")
                    }
                    _ => None,
                };
                assert_eq!(def.geometry, expected, "{label}");
                match def.geometry {
                    Some(Geometry::Direction) => {
                        assert_eq!(def.ty, InputType::Vector, "{label}");
                        assert_eq!(def.unit, Some(Unit::Uvz), "{label}");
                    }
                    Some(kind) => {
                        let ty = if kind == Geometry::Number {
                            InputType::Number
                        } else {
                            InputType::Vector
                        };
                        assert_eq!(def.ty, ty, "{label}");
                        assert_eq!(def.unit, Some(Unit::Share), "{label}");
                        assert_eq!(def.range, Some([Some(0.), Some(1.)]), "{label}");
                    }
                    None => {}
                }
            }
        }
    }
}
