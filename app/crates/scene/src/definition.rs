//! The fixture definition as the renderer reads it: its type, modes, dimensions, lens and lamp.

use serde::{Deserialize, Serialize};

pub const LASER_PROJECTOR: &str = "Laser Projector";

/// The type of a Philips Hue light: a lamp a Hue bridge plays.
pub const HUE_LIGHT: &str = "Hue Light";

/// The types of a hazer and a smoke machine: what the stage's
/// simulated haze is made by.
pub const HAZER: &str = "Hazer";
pub const SMOKE: &str = "Smoke";

/// What carries a fixture's light from Luma to the thing itself. A
/// definition says which, by its type, and everything that treats one kind
/// of fixture unlike another asks here: the patch, the evaluator's heads,
/// the housing the stage draws, and which output plays it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Drive {
    /// Channels of a DMX universe, at an address in the patch.
    Dmx,
    /// A point stream to a DAC: a box that scans a beam through its
    /// aperture, with no heads, no channels and no address.
    Laser,
    /// A colour per cell, streamed to a Hue bridge that owns the lamp: no
    /// channels and no address.
    Hue,
    /// Haze, which the stage's simulation makes where the machine stands
    /// and throws it the way it faces: no heads, no channels and no address.
    Haze,
}

impl Drive {
    #[must_use]
    pub fn of(kind: &str) -> Self {
        match kind {
            LASER_PROJECTOR => Drive::Laser,
            HUE_LIGHT => Drive::Hue,
            HAZER | SMOKE => Drive::Haze,
            _ => Drive::Dmx,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Definition {
    /// A library (`lib:<id>`) fixture's build: its meshes, joints, cells and
    /// lenses in housing space. When present it is what the stage draws, and
    /// the fields below are only what search and the patch page read.
    /// Never serialized: it is rebuilt from the spec, not stored.
    #[serde(skip)]
    pub built: Option<std::sync::Arc<luma_fixture::Built>>,
    /// Fixture type; selects the mesh and the fallback cone.
    pub kind: String,
    /// Patchable modes; the head count comes from the patched one.
    pub modes: Vec<Mode>,
    pub physical: Option<Physical>,
}

/// A patchable mode. Only its head count matters here — the visualizer patches
/// DMX, not pixels.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Mode {
    /// Mode name, matched against `Fixture::mode_name`.
    pub name: String,
    /// Heads, kept opaque: only the length is read.
    #[serde(default)]
    pub heads: Vec<serde_json::Value>,
}

/// The fixture's physical block: dimensions, pixel grid, lens and lamp.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Physical {
    pub dimensions: Option<Dimensions>,
    /// Pixel grid, for procedural bars and matrices.
    pub layout: Option<Layout>,
    /// Lens block — the source of cone geometry.
    pub lens: Option<Lens>,
    /// Light source — the source of the fixture's output
    /// (`luminaire::output_lumens`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bulb: Option<Bulb>,
}

/// The lamp, as far as light output goes.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Bulb {
    /// The lamp's rating in lumens, before the optics. Zero means unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lumens: Option<f32>,
    /// Measured lumens out of the front of the whole fixture, from a
    /// datasheet. A library fixture carries it, and when present it wins over the lamp rating.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_lumens: Option<f32>,
}

/// Millimetres.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Dimensions {
    pub width: f32,
    pub height: f32,
    pub depth: f32,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Layout {
    pub width: u32,
    pub height: u32,
}

/// Lens block. A fixed lens repeats one value; a zoom lens gives a range and,
/// with no zoom channel in the state model, the renderer sits at mid-zoom.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Lens {
    /// Narrow end of the beam angle, degrees. Zero means "unknown".
    pub degrees_min: f32,
    /// Wide end of the beam angle, degrees. Zero means "unknown".
    pub degrees_max: f32,
    /// Measured front-lens radius in metres, from a spec sheet. When present it wins over the per-class stand-in in
    /// [`crate::luminaire::lens_for`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub radius_m: Option<f32>,
    /// Measured distance in metres from the head's tilt pivot forward along
    /// the beam axis to the lens centre (GDTF's `Beam` position). When present
    /// it wins over the head mesh's front face in `frame::lens_centre`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset_m: Option<f32>,
}

impl Definition {
    #[must_use]
    pub fn head_count(&self, mode_name: &str) -> usize {
        self.modes
            .iter()
            .find(|m| m.name == mode_name)
            .map_or(0, |m| m.heads.len())
    }

    #[must_use]
    pub fn drive(&self) -> Drive {
        Drive::of(&self.kind)
    }

    /// How far ahead of its origin, along the mount normal, a laser
    /// projector's aperture is: the middle of its front face, just proud of
    /// it, where its glass is. The beam leaves from here, in the picture
    /// and in the solve.
    #[must_use]
    pub fn aperture_m(&self) -> f32 {
        self.dimensions_m()[2] / 2.0 + 0.006
    }

    /// A laser projector's exit window, width and height in metres: the glass
    /// its light leaves through, in the middle of its front face.
    #[must_use]
    pub fn exit_window_m(&self) -> [f32; 2] {
        let [w, h, _] = self.dimensions_m();
        [w * 0.34, h * 0.28]
    }

    /// Physical size in metres, defaulting each missing axis to 300 mm the way
    /// `extractPhysicalDimensions` does.
    #[must_use]
    pub fn dimensions_m(&self) -> [f32; 3] {
        let d = self.physical.as_ref().and_then(|p| p.dimensions.as_ref());
        let axis = |v: f32| if v > 0.0 { v / 1000.0 } else { 0.3 };
        d.map_or([0.3; 3], |d| [axis(d.width), axis(d.height), axis(d.depth)])
    }
}
