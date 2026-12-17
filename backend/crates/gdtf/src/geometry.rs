//! The geometry tree of a mode ("Geometry Collect"), and the pan, tilt and beam
//! found in it, built in housing space.

use glam::{DMat3, DMat4, DVec3, Mat4, Vec3};
use luma_fixture::spec::Drive;
use luma_fixture::{
    default_materials, Built, Cell, Emitter, EmitterShape, Head, Joint, JointKind, MaterialSlot,
    Mesh, Node as BuiltNode, Source,
};
use roxmltree::Node;

use crate::value::{float, position};
use crate::{child, refuse, text, Beam, Note, Refused};

const MAX_GEOMETRIES: usize = 4096;
/// How near 1 the cosine between a head's axis and the one Luma turns about
/// must be: a quarter of a degree.
const ALIGNED: f64 = 1.0 - 1e-5;
/// Metres the tilt pivot may sit off the pan axis.
const ON_AXIS: f64 = 1e-3;
const LENS_SIDES: u32 = 32;

/// GDTF's `(x, y, z)` as housing space's `(x, z, -y)`.
const HOUSING_FROM_GDTF: DMat3 = DMat3::from_cols(DVec3::X, DVec3::NEG_Z, DVec3::Y);

/// Every kind of geometry that is a part with a place and nothing Luma must
/// model to draw and aim the head. `GeometryReference` and `Laser` are not
/// here: each is light this crate does not read.
const PARTS: [&str; 16] = [
    "Geometry",
    "Axis",
    "Beam",
    "FilterBeam",
    "FilterColor",
    "FilterGobo",
    "FilterShaper",
    "MediaServerLayer",
    "MediaServerCamera",
    "MediaServerMaster",
    "Display",
    "WiringObject",
    "Inventory",
    "Structure",
    "Support",
    "Magnet",
];

/// The tree under a mode's top geometry, parents first.
pub struct Tree<'a, 'i> {
    parts: Vec<Part<'a, 'i>>,
}

struct Part<'a, 'i> {
    node: Node<'a, 'i>,
    name: &'a str,
    parent: Option<usize>,
    local: DMat4,
    /// Its frame in the fixture's GDTF space, with every axis at 0.
    world: DMat4,
}

impl<'a, 'i> Tree<'a, 'i> {
    pub fn read(fixture: Node<'a, 'i>, top: &str) -> Result<Self, Refused> {
        let top = child(fixture, "Geometries")
            .and_then(|all| {
                all.children()
                    .find(|n| n.is_element() && n.attribute("Name") == Some(top))
            })
            .ok_or_else(|| Refused(format!("no top level geometry {top:?}")))?;
        let mut tree = Self { parts: Vec::new() };
        tree.add(top, None)?;
        let mut next = 0;
        while next < tree.parts.len() {
            for node in tree.parts[next].node.children() {
                tree.add(node, Some(next))?;
            }
            next += 1;
        }
        Ok(tree)
    }

    fn add(&mut self, node: Node<'a, 'i>, parent: Option<usize>) -> Result<(), Refused> {
        let tag = node.tag_name().name();
        if matches!(tag, "GeometryReference" | "Laser") {
            return refuse(format!("{tag} {:?} is not supported", text(node, "Name")));
        }
        if !PARTS.contains(&tag) {
            return Ok(());
        }
        if self.parts.len() == MAX_GEOMETRIES {
            return refuse("too many geometries");
        }
        let local = position(node)?;
        self.parts.push(Part {
            node,
            name: text(node, "Name"),
            parent,
            local,
            world: parent.map_or(local, |p| self.parts[p].world * local),
        });
        Ok(())
    }

    pub fn find(&self, name: &str) -> Result<usize, Refused> {
        let mut named = (0..self.parts.len()).filter(|&i| self.parts[i].name == name);
        match (named.next(), named.next()) {
            (Some(i), None) => Ok(i),
            (None, _) => refuse(format!("no geometry {name:?} in this mode")),
            (Some(_), Some(_)) => refuse(format!("two geometries are named {name:?}")),
        }
    }

    fn carries(&self, above: usize, mut below: usize) -> bool {
        while let Some(parent) = self.parts[below].parent {
            if parent == above {
                return true;
            }
            below = parent;
        }
        false
    }

    pub fn note_models(&self, notes: &mut Vec<Note>) {
        notes.extend(self.parts.iter().filter_map(|p| {
            let model = p.node.attribute("Model").filter(|m| !m.is_empty())?;
            Some(Note::Undrawn {
                geometry: p.name.into(),
                model: model.into(),
            })
        }));
    }
}

/// The parts of a moving head in its [`Tree`].
pub struct Rig {
    pan: Axis,
    tilt: Axis,
    lens: usize,
    pub beam: Beam,
}

#[derive(Clone, Copy)]
pub struct Axis {
    part: usize,
    /// What turns a GDTF angle of this axis into Luma's: `1` or `-1`.
    pub sense: f64,
}

impl Rig {
    pub fn pan(&self) -> Axis {
        self.pan
    }

    pub fn tilt(&self) -> Axis {
        self.tilt
    }

    /// The head `pan` and `tilt` (geometry names) turn. Luma aims every head
    /// as one that hangs straight, pans about the vertical and tilts about the
    /// horizontal through the point it pans over, and this refuses any other.
    pub fn find(tree: &Tree, pan: &str, tilt: &str) -> Result<Self, Refused> {
        let (pan, tilt) = (tree.find(pan)?, tree.find(tilt)?);
        for part in [pan, tilt].map(|i| &tree.parts[i]) {
            if !part.node.has_tag_name("Axis") {
                return refuse(format!("{:?} turns but is not an Axis", part.name));
            }
        }
        let mut beams = (0..tree.parts.len()).filter(|&i| tree.parts[i].node.has_tag_name("Beam"));
        let lens = match (beams.next(), beams.next()) {
            (Some(lens), None) => lens,
            (None, _) => return refuse("no Beam"),
            (Some(_), Some(_)) => return refuse("more than one Beam"),
        };
        if !tree.carries(pan, tilt) || !tree.carries(tilt, lens) {
            return refuse("the beam is not on a tilt axis on a pan axis");
        }
        let [p, t, l] = [pan, tilt, lens].map(|i| tree.parts[i].world);
        let sense = |axis: DVec3, luma: DVec3, what: &str| match axis.dot(luma) {
            along if along > ALIGNED => Ok(1.0),
            along if along < -ALIGNED => Ok(-1.0),
            _ => refuse(format!("the {what} axis is not square to the base")),
        };
        if l.z_axis.truncate().dot(DVec3::Z) < ALIGNED {
            return refuse("the beam does not leave straight down at rest");
        }
        if (p.w_axis - t.w_axis).truncate().truncate().length() > ON_AXIS {
            return refuse("the tilt axis is off the pan axis");
        }
        Ok(Self {
            pan: Axis {
                part: pan,
                sense: sense(p.z_axis.truncate(), DVec3::Z, "pan")?,
            },
            tilt: Axis {
                part: tilt,
                sense: sense(t.x_axis.truncate(), DVec3::NEG_X, "tilt")?,
            },
            lens,
            beam: beam(tree.parts[lens].node)?,
        })
    }

    /// The build, and the middle of the base plate in its space. `travel` is
    /// pan's and tilt's, in Luma's degrees.
    pub fn build(&self, tree: &Tree, travel: [[f32; 2]; 2]) -> (Built, Vec3) {
        let pivot = HOUSING_FROM_GDTF * tree.parts[self.tilt.part].world.w_axis.truncate();
        let housing = DMat4::from_mat3_translation(HOUSING_FROM_GDTF, -pivot);
        // The tree's parts follow the housing root, which is node 0.
        let node = |part: usize| part + 1;
        let joint = |kind, axis: Axis, about: DVec3, range| Joint {
            kind,
            node: node(axis.part),
            axis: (about * axis.sense).as_vec3(),
            range: Some(range),
            rest: 0.0,
            drive: Drive::Dmx,
            per_head: false,
            element: None,
        };
        let mut nodes = vec![BuiltNode {
            name: "fixture".into(),
            parent: None,
            local: Mat4::IDENTITY,
            meshes: Vec::new(),
            joint: None,
            element: None,
        }];
        nodes.extend(tree.parts.iter().enumerate().map(|(i, part)| {
            BuiltNode {
                name: part.name.into(),
                parent: Some(part.parent.map_or(0, node)),
                local: match part.parent {
                    Some(_) => part.local,
                    None => housing * part.local,
                }
                .as_mat4(),
                meshes: Vec::new(),
                joint: [self.pan.part, self.tilt.part].iter().position(|&p| p == i),
                element: None,
            }
        }));
        #[allow(clippy::cast_possible_truncation)]
        let radius = self.beam.radius as f32;
        let lens = node(self.lens);
        let size = [2.0 * radius; 2];
        nodes[lens].meshes.push(disc(radius));
        let built = Built {
            nodes,
            joints: vec![
                joint(JointKind::Pan, self.pan, DVec3::Z, travel[0]),
                joint(JointKind::Tilt, self.tilt, DVec3::X, travel[1]),
            ],
            cells: vec![Cell {
                index: 0,
                node: Some(lens),
                centre: Vec3::ZERO,
                normal: Vec3::NEG_Z,
                size,
                emitters: vec![Emitter {
                    centre: Vec3::ZERO,
                    normal: Vec3::NEG_Z,
                    u: Vec3::X,
                    size,
                    shape: EmitterShape::Circle,
                    material: MaterialSlot::Emitter,
                    colour: None,
                }],
            }],
            heads: vec![Head {
                node: lens,
                lens_centre: Vec3::ZERO,
                beam: Vec3::NEG_Z,
                size,
                round: true,
            }],
            sources: vec![Source {
                node: lens,
                position: Vec3::ZERO,
                cells: vec![0],
            }],
            materials: default_materials(),
            housing_from_spec: housing.as_mat4(),
        };
        (built, housing.w_axis.truncate().as_vec3())
    }
}

/// "Geometry Type Beam", with the defaults of its table.
fn beam(node: Node) -> Result<Beam, Refused> {
    let kind = node.attribute("BeamType").unwrap_or("Wash");
    if !matches!(kind, "Wash" | "Spot" | "PC" | "Fresnel") {
        return refuse(format!("a {kind} beam is not a round beam"));
    }
    // Zero lumens is a lamp nobody measured, and is kept.
    let within = |attribute: &str, default: f64, most: f64| {
        let v = float(node, attribute, default)?;
        if (v > 0.0 || attribute == "LuminousFlux" && v == 0.0) && v <= most {
            return Ok(v);
        }
        refuse(format!("{attribute} {v} is out of range"))
    };
    Ok(Beam {
        beam_angle: within("BeamAngle", 25.0, 180.0)?,
        field_angle: within("FieldAngle", 25.0, 180.0)?,
        lumens: within("LuminousFlux", 10_000.0, 1e9)?,
        kelvin: within("ColorTemperature", 6000.0, 1e6)?,
        radius: within("BeamRadius", 0.05, 10.0)?,
    })
}

/// The lens: a disc at the beam's origin, facing the way it leaves.
#[allow(clippy::cast_precision_loss)]
fn disc(radius: f32) -> Mesh {
    let rim = (0..LENS_SIDES).map(|i| {
        let (y, x) = (i as f32 / LENS_SIDES as f32 * std::f32::consts::TAU).sin_cos();
        [x * radius, y * radius, 0.0]
    });
    let positions: Vec<[f32; 3]> = std::iter::once([0.0; 3]).chain(rim).collect();
    Mesh {
        material: MaterialSlot::Emitter,
        cell: Some(0),
        normals: vec![Vec3::NEG_Z.to_array(); positions.len()],
        positions,
        indices: (0..LENS_SIDES)
            .flat_map(|i| [0, (i + 1) % LENS_SIDES + 1, i + 1])
            .collect(),
        pattern: None,
        uvs: Vec::new(),
    }
}
