//! The fixture definition as the renderer reads it: its type, modes, dimensions, lens and lamp.

use std::sync::Arc;

use glam::{DMat3, DMat4, DQuat, Mat3, Mat4, Vec3};
use luma_fixture::Built;
use serde::{Deserialize, Serialize};

use crate::aabb::Aabb;
use crate::mesh::Glb;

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
    /// The housing an imported fixture's file brought, drawn over `built`.
    #[serde(skip)]
    pub imported: Option<Arc<Imported>>,
    /// Fixture type; selects the mesh and the fallback cone.
    pub kind: String,
    /// Patchable modes; the head count comes from the patched one.
    pub modes: Vec<Mode>,
    pub physical: Option<Physical>,
}

/// What an imported fixture's build has no field for. Its `built` poses the
/// parts and draws their lenses.
pub struct Imported {
    /// The middle of the base plate in housing space: where it is mounted.
    pub base_plate: Vec3,
    /// The nodes of `built` a channel may turn, with a joint there or not.
    pub turned: Vec<usize>,
    pub models: Vec<Model>,
    /// The optics of each of the build's heads, in their order.
    pub beams: Vec<Beam>,
}

/// The optics of a GDTF `Beam` geometry, with the specification's defaults for
/// what its file leaves out.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Beam {
    /// Degrees across.
    pub beam_angle: f64,
    /// Degrees across.
    pub field_angle: f64,
    /// Zero if nobody measured it.
    pub lumens: f64,
    pub kelvin: f64,
    /// Metres, at the lens.
    pub radius: f64,
}

impl Imported {
    /// The beams, if they do not all light alike. Those that do are what
    /// [`Physical`] says of the whole fixture, and none are returned.
    #[must_use]
    pub fn mixed_beams(&self) -> &[Beam] {
        let light = |beam: &Beam| [beam.beam_angle, beam.field_angle, beam.lumens];
        if self.beams.windows(2).all(|b| light(&b[0]) == light(&b[1])) {
            return &[];
        }
        &self.beams
    }

    /// The node of `built`, the build this housing is drawn over, that
    /// `link` names: what an MVR `ChildPosition` says a child is held by. A
    /// link is the names down from the mode's top geometry, joined by dots.
    /// A lone name is read too, since a file's geometry names are unique.
    ///
    /// Only an imported build's nodes have the names its file gave them, so
    /// only one can be asked.
    ///
    /// # Errors
    /// Not exactly one geometry of this mode goes by `link`.
    pub fn geometry(&self, built: &Built, link: &str) -> Result<usize, LinkError> {
        // Node 0 is the housing, which the file has no name for, and it may
        // leave a geometry nameless.
        let mut named = (1..built.nodes.len()).filter(|&node| {
            let name = &built.nodes[node].name;
            !name.is_empty() && (name == link || is_path(built, node, link))
        });
        match (named.next(), named.next()) {
            (Some(node), None) => Ok(node),
            (Some(_), Some(_)) => Err(LinkError::Ambiguous),
            (None, _) => Err(LinkError::Unknown),
        }
    }

    /// What a child linked to `link` hangs from while the motors are home and
    /// the fixture's rest aim is `aim` (`[pan, tilt]` radians).
    #[must_use]
    pub fn hold(&self, built: &Built, link: &str, aim: [f32; 2]) -> Hold {
        // Housing axes in a geometry's own: GDTF's `(x, y, z)` is `(x, z, -y)`.
        const UPRIGHT: Mat3 = Mat3::from_cols(Vec3::X, Vec3::Z, Vec3::NEG_Y);
        let found = self.geometry(built, link);
        // The housing's root stands in for a geometry that is not there.
        let node = found.unwrap_or(0);
        let held = crate::library::held_by(built, node, &[], aim)
            * match found {
                Ok(_) => Mat4::from_mat3(UPRIGHT),
                Err(_) => Mat4::from_translation(self.base_plate),
            };
        let held = held.as_dmat4();
        let mut above = Some(node);
        let moves = std::iter::from_fn(|| {
            let node = above?;
            above = built.nodes[node].parent;
            Some(node)
        })
        .any(|node| self.turned.contains(&node));
        Hold {
            // Rigid to the last digit of an `f64`, which the build's are not.
            frame: DMat4::from_rotation_translation(
                DQuat::from_mat3(&DMat3::from_mat4(held)).normalize(),
                held.w_axis.truncate(),
            ),
            moves,
            missing: found.err(),
        }
    }
}

/// What a child hangs from on its parent.
#[derive(Clone, Copy, Debug)]
pub struct Hold {
    /// The geometry under the fixture's pose, in housing axes: where it is
    /// with the motors home. The base plate when it is `missing`.
    pub frame: DMat4,
    /// Whether the fixture's motors carry it, or a control whose angle is not
    /// known may: `frame` is then not where it is.
    pub moves: bool,
    /// Why there is no such geometry.
    pub missing: Option<LinkError>,
}

impl Hold {
    /// A parent whose geometries cannot be asked for.
    pub const UNREAD: Hold = Hold {
        frame: DMat4::IDENTITY,
        moves: false,
        missing: Some(LinkError::Unread),
    };
}

/// Whether `link` is every name from the top geometry down to `node`. Read
/// from the end, so a dot inside a name is not taken for a step.
fn is_path(built: &Built, mut node: usize, mut link: &str) -> bool {
    while let Some(above) = link.strip_suffix(built.nodes[node].name.as_str()) {
        match built.nodes[node].parent {
            None | Some(0) => return above.is_empty(),
            Some(parent) => node = parent,
        }
        let Some(rest) = above.strip_suffix('.') else {
            return false;
        };
        link = rest;
    }
    false
}

/// Why a link to a geometry names no one place to hold a child.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkError {
    /// The parent has no geometry to name: it is no imported fixture, or its
    /// file is not here, or Luma cannot read the mode it is in.
    Unread,
    /// The mode has no such geometry, though another mode of its file may.
    Unknown,
    /// More than one geometry goes by it.
    Ambiguous,
}

impl std::fmt::Display for LinkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            LinkError::Unread => "its parent has no GDTF geometry Luma can read",
            LinkError::Unknown => "its parent's mode has no such geometry",
            LinkError::Ambiguous => "its parent has more than one geometry of that name",
        })
    }
}

/// A model on one node of a build.
pub struct Model {
    /// Its place in [`luma_fixture::Built::nodes`].
    pub node: usize,
    /// The model's space to the node's frame.
    pub local: Mat4,
    /// Stable across all modes that use the same file and model.
    pub asset: Arc<str>,
    pub glb: Arc<Glb>,
}

impl std::fmt::Debug for Imported {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Imported")
            .field("base_plate", &self.base_plate)
            .field("models", &self.models.len())
            .field("beams", &self.beams)
            .finish()
    }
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

    /// The box of a library build at rest, its imported models included.
    #[must_use]
    pub fn built_bounds(&self) -> Option<(Vec3, Vec3)> {
        let built = self.built.as_ref()?;
        let worlds = built.world_matrices(&[]);
        let models = self.imported.iter().flat_map(|i| &i.models);
        models
            .map(|m| {
                let (lo, hi) = m.glb.bounds();
                let posed = Aabb::new(lo, hi).transformed(worlds[m.node] * m.local);
                (posed.min, posed.max)
            })
            .chain(built.bounds())
            .reduce(|(lo, hi), (a, b)| (lo.min(a), hi.max(b)))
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
