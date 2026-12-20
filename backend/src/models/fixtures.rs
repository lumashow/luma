use luma_scene::patch::{Blocks, Footprint};
use serde::{Deserialize, Serialize};

use super::fixture_row::FixtureRow;

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
pub enum ChannelType {
    Intensity,
    Colour,
    Pan,
    Tilt,
    Beam,
    Shutter,
    Speed,
    Gobo,
    Prism,
    Effect,
    Maintenance,
    Nothing,
    Unknown,
}

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
pub enum ChannelColour {
    Red,
    Green,
    Blue,
    White,
    Amber,
    UV,
    Cyan,
    Magenta,
    Yellow,
    Lime,
    None,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct FixtureDefinition {
    pub manufacturer: String,
    pub model: String,
    #[serde(rename = "type")]
    pub type_: String,
    #[serde(default)]
    pub channels: Vec<Channel>,
    #[serde(default)]
    pub modes: Vec<Mode>,
    pub physical: Option<Physical>,
    /// Set on a definition lowered from the fixture library (`lib:<id>`):
    /// the spec's build and travel, which the definition's own fields cannot carry.
    #[serde(skip)]
    pub library: Option<std::sync::Arc<crate::fixtures::library::Source>>,
}

/// The `<Type>` of a laser projector: a fixture Luma draws beams with from
/// laser clips, through a point stream to a DAC rather than DMX.
pub const LASER_PROJECTOR: &str = luma_scene::definition::LASER_PROJECTOR;

pub use luma_scene::definition::Drive;

/// The fixture path of the laser projector. It is built in
/// (`crate::fixtures::built_in`), not a file: every projector is a box
/// with an aperture, so there is one definition, with no channels, and what
/// tells two projectors apart is their settings (`crate::laser::Settings`).
pub const LASER_PROJECTOR_PATH: &str = "builtin:laser-projector";

/// The `<Type>` of a Philips Hue light: a lamp a Hue bridge plays, a colour
/// per cell.
pub const HUE_LIGHT: &str = luma_scene::definition::HUE_LIGHT;

/// The fixture path of a Hue light. Built in like the laser projector, and
/// for the same reason: the bridge knows what each of its lamps is and mixes
/// its colour, so there is one definition and no library of models. A
/// fixture's bridge and lamp are its route (`fixture_routes`).
pub const HUE_LIGHT_PATH: &str = "builtin:hue-light";
/// The one mode of a Hue light: a lamp of one cell.
pub const HUE_LIGHT_MODE: &str = "Bulb";

/// The `<Type>` of a hazer: a machine the stage's simulated haze comes out
/// of, not a DMX fixture (`luma_scene::definition::Drive::Haze`).
pub const HAZER: &str = luma_scene::definition::HAZER;

/// The fixture path of the built-in hazer. Built in for the same reason as
/// the laser projector: the stage makes its haze, so a hazer is where it
/// stands and the way it faces, and one definition says all of that.
pub const HAZER_PATH: &str = "builtin:hazer";
/// The one mode of the hazer.
pub const HAZER_MODE: &str = "Haze";

impl FixtureDefinition {
    /// Whether Luma can drive `mode`'s light: false for a library mode it
    /// cannot light (its colour only through presets of unknown colour).
    /// Any other definition is taken as it comes.
    pub fn supports_mode(&self, mode: &str) -> bool {
        self.library
            .as_ref()
            .and_then(|source| source.light.get(mode))
            .is_none_or(|light| light.lights())
    }

    /// How this fixture is driven: over DMX, as a laser projector
    /// ([`LASER_PROJECTOR`]) through a DAC, or as a Hue light ([`HUE_LIGHT`])
    /// through its bridge.
    pub fn drive(&self) -> Drive {
        Drive::of(&self.type_)
    }

    /// Pan and tilt travel, `[lo, hi]` degrees from home. A library fixture's
    /// is its spec's joint range, which can be asymmetric. Any other
    /// definition's focus block gives only the full sweep (540 and 270 when it
    /// says nothing), centred on home.
    pub fn travel(&self) -> [[f32; 2]; 2] {
        if let Some(travel) = self.library.as_ref().map(|l| l.travel) {
            return travel;
        }
        let focus = self.physical.as_ref().and_then(|p| p.focus.as_ref());
        [
            focus.and_then(|f| f.pan_max).unwrap_or(540),
            focus.and_then(|f| f.tilt_max).unwrap_or(270),
        ]
        .map(|full| [-(full as f32) / 2.0, full as f32 / 2.0])
    }

    pub fn moves(&self, mode: &Mode) -> [bool; 2] {
        let has = |kind: ChannelType| {
            mode.channels.iter().any(|mode_channel| {
                self.channels
                    .iter()
                    .find(|c| c.name == mode_channel.name)
                    .is_some_and(|c| c.get_type() == kind)
            })
        };
        [has(ChannelType::Pan), has(ChannelType::Tilt)]
    }

    /// Returns true if the given mode has a color wheel (Colour or Gobo channel with color capabilities).
    /// Color wheel fixtures need the color's luminance applied to the dimmer since
    /// the wheel can only select discrete colors, not brightness.
    pub fn has_color_wheel(&self, mode: &Mode) -> bool {
        mode.channels.iter().any(|mode_channel| {
            let channel = match self.channels.iter().find(|c| c.name == mode_channel.name) {
                Some(c) => c,
                None => return false,
            };
            let ch_type = channel.get_type();
            let ch_colour = channel.get_colour();
            // Color wheel channels are Colour or Gobo type with no specific color (None)
            // and have capabilities defining the color slots
            (ch_type == ChannelType::Colour || ch_type == ChannelType::Gobo)
                && ch_colour == ChannelColour::None
                && !channel.capabilities.is_empty()
        })
    }
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Channel {
    pub name: String,
    #[serde(default)]
    pub preset: Option<String>,
    pub group: Option<Group>,
    #[serde(default)]
    pub capabilities: Vec<Capability>,
    /// Set on a channel lowered from the fixture library: the byte of a
    /// resolved value it is, which says what it is without any name sniffing.
    #[serde(skip)]
    pub lowered: Option<Box<crate::fixtures::library::Lowered>>,
}

impl Channel {
    pub fn get_type(&self) -> ChannelType {
        if let Some(lowered) = &self.lowered {
            return lowered.channel_type();
        }
        if let Some(preset) = &self.preset {
            if preset.starts_with("Intensity") {
                return ChannelType::Intensity;
            }
            if preset.starts_with("Color") || preset.starts_with("Colour") {
                return ChannelType::Colour;
            } // Generic color
            if preset.starts_with("Speed") {
                // `SpeedPanTiltFastSlow` and its kin name pan and tilt too,
                // but they are the motor speed, not a position.
                return ChannelType::Speed;
            }
            if preset.contains("Pan") {
                return ChannelType::Pan;
            }
            if preset.contains("Tilt") {
                return ChannelType::Tilt;
            }
            if preset.contains("Shutter") || preset.contains("Strobe") {
                return ChannelType::Shutter;
            }
        }

        if let Some(group) = &self.group {
            match group.value.as_str() {
                "Intensity" => ChannelType::Intensity,
                "Colour" => ChannelType::Colour,
                "Pan" => ChannelType::Pan,
                "Tilt" => ChannelType::Tilt,
                "Beam" => ChannelType::Beam,
                "Shutter" => ChannelType::Shutter,
                "Speed" => ChannelType::Speed,
                "Gobo" => ChannelType::Gobo,
                "Prism" => ChannelType::Prism,
                "Effect" => ChannelType::Effect,
                "Maintenance" => ChannelType::Maintenance,
                "Nothing" => ChannelType::Nothing,
                _ => ChannelType::Unknown,
            }
        } else {
            // Fallback to name parsing
            let name = self.name.to_lowercase();
            if name.contains("red")
                || name.contains("green")
                || name.contains("blue")
                || name.contains("white")
                || name.contains("amber")
                || name.contains("color")
            {
                ChannelType::Intensity // RGB channels are grouped as intensity
            } else if name.contains("dimmer") {
                ChannelType::Intensity
            } else if name.contains("strobe") || name.contains("shutter") {
                ChannelType::Shutter
            } else if name.contains("pan") {
                ChannelType::Pan
            } else if name.contains("tilt") {
                ChannelType::Tilt
            } else {
                ChannelType::Unknown
            }
        }
    }

    /// Whether this channel changes the light's *colour* at all.
    ///
    /// A different question from [`Channel::get_colour`], which answers "which
    /// of the primaries this codebase mixes does it drive" and so has to return
    /// one of a closed set the DMX path can act on. Definitions carry colour
    /// controls that answer the first question and not the second — an HSV par
    /// is `IntensityHue` / `IntensitySaturation`, a six-colour engine adds
    /// `IntensityIndigo` — and a classifier that only asked
    /// the mixer's question called every full-colour par patched in HSV mode a
    /// colourless dimmer.
    #[must_use]
    pub fn carries_colour(&self) -> bool {
        if self.get_colour() != ChannelColour::None {
            return true;
        }
        self.preset.as_deref().is_some_and(|preset| {
            matches!(
                preset,
                "IntensityHue" | "IntensitySaturation" | "IntensityIndigo"
            )
        })
    }

    pub fn get_colour(&self) -> ChannelColour {
        if let Some(lowered) = &self.lowered {
            return lowered.channel_colour();
        }
        if let Some(preset) = &self.preset {
            match preset.as_str() {
                "IntensityRed" => return ChannelColour::Red,
                "IntensityGreen" => return ChannelColour::Green,
                "IntensityBlue" => return ChannelColour::Blue,
                "IntensityWhite" => return ChannelColour::White,
                "IntensityAmber" => return ChannelColour::Amber,
                "IntensityUV" => return ChannelColour::UV,
                "IntensityCyan" => return ChannelColour::Cyan,
                "IntensityMagenta" => return ChannelColour::Magenta,
                "IntensityYellow" => return ChannelColour::Yellow,
                "IntensityLime" => return ChannelColour::Lime,
                _ => {}
            }
        }

        // Fallback to name
        let name = self.name.to_lowercase();
        if name.contains("red") {
            ChannelColour::Red
        } else if name.contains("green") {
            ChannelColour::Green
        } else if name.contains("blue") {
            ChannelColour::Blue
        } else if name.contains("white") {
            ChannelColour::White
        } else if name.contains("amber") {
            ChannelColour::Amber
        } else if name.contains("uv") {
            ChannelColour::UV
        } else if name.contains("cyan") {
            ChannelColour::Cyan
        } else if name.contains("magenta") {
            ChannelColour::Magenta
        } else if name.contains("yellow") {
            ChannelColour::Yellow
        } else if name.contains("lime") {
            ChannelColour::Lime
        } else {
            ChannelColour::None
        }
    }
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Group {
    pub byte: u8,
    pub value: String,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Capability {
    pub min: u8,
    pub max: u8,
    #[serde(default)]
    pub preset: Option<String>,
    // `res1`/`res2` carry a capability's resources; `res`, `color` and `color_2` are the alternatives.
    #[serde(default)]
    pub res1: Option<String>,
    #[serde(default)]
    pub res2: Option<String>,
    #[serde(default)]
    pub res: Option<String>,
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default)]
    pub color_2: Option<String>,
    pub label: String,
}

impl Capability {
    pub fn is_strobe(&self) -> bool {
        if let Some(preset) = &self.preset {
            if preset.contains("Strobe") {
                return true;
            }
        }
        let label = self.label.to_lowercase();
        label.contains("strobe")
    }
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Mode {
    pub name: String,
    #[serde(default)]
    pub channels: Vec<ModeChannel>,
    #[serde(default)]
    pub heads: Vec<Head>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct ModeChannel {
    pub number: u32,
    pub name: String,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Head {
    pub channels: Vec<u32>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Physical {
    pub dimensions: Option<Dimensions>,
    pub layout: Option<Layout>,
    pub bulb: Option<Bulb>,
    pub lens: Option<Lens>,
    pub focus: Option<Focus>,
    pub technical: Option<Technical>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Bulb {
    #[serde(rename = "type")]
    pub type_: Option<String>,
    pub lumens: Option<u32>,
    /// Lumens out of the whole fixture, from a datasheet. A
    /// library fixture lowers its `optics.lumens` here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_lumens: Option<f32>,
    pub colour_temperature: Option<u32>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Lens {
    pub name: Option<String>,
    pub degrees_min: Option<f32>,
    pub degrees_max: Option<f32>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Focus {
    #[serde(rename = "type")]
    pub type_: Option<String>,
    pub pan_max: Option<u32>,
    pub tilt_max: Option<u32>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Technical {
    pub power_consumption: Option<u32>,
    pub dmx_connector: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Dimensions {
    pub weight: f32,
    pub width: f32,
    pub height: f32,
    pub depth: f32,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Layout {
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct FixtureEntry {
    pub manufacturer: String,
    pub model: String,
    /// What a patch row stores in `fixture_path`: a built-in's path
    /// (`builtin:<name>`), `lib:<id>`, or a venue's imported
    /// `gdtf:<venue>/<sha256>/<mode>`.
    pub path: String,
    /// A library fixture's index entry: its modes with their footprints and
    /// how well it has been checked. `None` for anything else.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub library: Option<crate::fixtures::library::Entry>,
}

/// What a GDTF file gave the venue that imported it.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct GdtfImport {
    /// A fixture for each mode Luma can drive.
    pub added: Vec<FixtureEntry>,
    pub skipped: Vec<SkippedMode>,
}

/// A mode of an imported file that Luma cannot drive.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct SkippedMode {
    pub name: String,
    pub reason: String,
}

/// A light of the venue: what it is, and where DMX reaches it if anything
/// does. It is in the room whether or not it is patched.
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(try_from = "FixtureRow", into = "FixtureRow")]
pub struct PatchedFixture {
    pub id: String,
    pub uid: Option<String>,
    pub venue_id: String,
    /// Console fixture number (e.g. "A012"), independent of its address and name.
    pub fixture_number: Option<String>,
    /// Another fixture whose console number this one uses. It can be absent
    /// from the venue after deletion. Each light keeps its own DMX address.
    pub multipatch_of: Option<String>,
    pub patch: Patch,
    /// What its mode takes over all its DMX breaks, patched or not.
    pub num_channels: i64,
    pub manufacturer: String,
    pub model: String,
    pub mode_name: String,
    pub fixture_path: String,
    pub label: Option<String>,
    /// Its addresses were set by hand, so auto-patch derives around them rather
    /// than over them.
    pub address_pinned: bool,
    /// This unit's pan motor runs against its definition, so its pan is sent
    /// with the DMX value inverted. Only the output knows: the stage, scores
    /// and poses keep the definition's sense.
    pub invert_pan: bool,
    pub invert_tilt: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Patch {
    /// DMX does not drive it, so it takes no address.
    NotDmx,
    Unpatched,
    At(Blocks),
}

impl Patch {
    /// The DMX breaks that have an address, by number.
    #[must_use]
    pub fn blocks(&self) -> &[(u32, Footprint)] {
        match self {
            Patch::At(blocks) => blocks.as_slice(),
            Patch::NotDmx | Patch::Unpatched => &[],
        }
    }
}

impl From<Footprint> for Patch {
    fn from(footprint: Footprint) -> Self {
        Patch::At(footprint.into())
    }
}

impl PatchedFixture {
    /// Whether channels of this type are sent inverted, coarse and fine alike.
    #[must_use]
    pub fn inverts(&self, channel: &ChannelType) -> bool {
        match channel {
            ChannelType::Pan => self.invert_pan,
            ChannelType::Tilt => self.invert_tilt,
            _ => false,
        }
    }

    /// Whether its addresses are of single DMX breaks, and not one of the whole
    /// mode.
    #[must_use]
    pub fn at_breaks(&self) -> bool {
        !self.patch.blocks().is_empty() && self.footprint().is_none()
    }

    /// The channels of a light whose whole mode is at one address. `None` for
    /// any other, so a caller that knows one address leaves a light with
    /// several alone. [`Patch::blocks`] has every address.
    #[must_use]
    pub fn footprint(&self) -> Option<Footprint> {
        match self.patch.blocks() {
            [(0, at)] if i64::from(at.channels()) == self.num_channels => Some(*at),
            _ => None,
        }
    }
}

/// The subset of a definition the renderer reads.
///
/// This module's types and [`luma_scene::definition`] are the same concept — a
/// fixture definition — declared twice, and this function is the standing cost of
/// that. It should collapse to one set of types that the golden JSON also
/// deserialises into.
impl From<&FixtureDefinition> for luma_scene::definition::Definition {
    fn from(def: &FixtureDefinition) -> Self {
        Self {
            built: def.library.as_ref().map(|l| l.built.clone()),
            imported: def
                .library
                .as_ref()
                .and_then(|l| l.import.as_ref())
                .map(|i| i.drawn.clone()),
            kind: def.type_.clone(),
            modes: def
                .modes
                .iter()
                .map(|mode| luma_scene::definition::Mode {
                    name: mode.name.clone(),
                    // Only the length is read (`Definition::head_count`); the
                    // renderer's head is deliberately opaque.
                    heads: mode.heads.iter().map(|_| serde_json::Value::Null).collect(),
                })
                .collect(),
            physical: def
                .physical
                .as_ref()
                .map(|p| luma_scene::definition::Physical {
                    dimensions: p
                        .dimensions
                        .as_ref()
                        .map(|d| luma_scene::definition::Dimensions {
                            width: d.width,
                            height: d.height,
                            depth: d.depth,
                        }),
                    layout: p.layout.as_ref().map(|l| luma_scene::definition::Layout {
                        width: l.width,
                        height: l.height,
                    }),
                    // Zero is the renderer's "unknown", which is what an absent
                    // attribute means.
                    lens: p.lens.as_ref().map(|l| luma_scene::definition::Lens {
                        degrees_min: l.degrees_min.unwrap_or(0.0),
                        degrees_max: l.degrees_max.unwrap_or(0.0),
                        // Spec-sheet values go here when the library carries them.
                        radius_m: None,
                        offset_m: None,
                    }),
                    bulb: p.bulb.as_ref().map(|b| luma_scene::definition::Bulb {
                        lumens: b.lumens.map(|l| l as f32),
                        output_lumens: b.output_lumens,
                    }),
                }),
        }
    }
}
