//! The geometry tree of a mode ("Geometry Collect"), and the pan, tilt and beam
//! found in it, built in housing space.

use std::collections::{BTreeMap, BTreeSet};

use glam::{DMat3, DMat4, DVec3, Mat4, Vec3};
use luma_fixture::control::CellRef;
use luma_fixture::spec::Drive;
use luma_fixture::{
    default_materials, Built, Cell, Emitter, EmitterShape, Head, Joint, JointKind, MaterialSlot,
    Mesh, Node as BuiltNode, Source,
};
use roxmltree::Node;

use crate::breaks::Use;
use crate::value::{float, position};
use crate::{child, name, refuse, text, Beam, Note, Refused};

const MAX_GEOMETRIES: usize = 4096;
/// XML nodes and attributes looked at through references, each of which repeats
/// its target's.
const MAX_REPEATED: usize = 16 * MAX_GEOMETRIES;
/// How near 1 the cosine between a head's axis and the one Luma turns about
/// must be: a quarter of a degree.
const ALIGNED: f64 = 1.0 - 1e-5;
/// Metres the tilt pivot may sit off the pan axis.
const ON_AXIS: f64 = 1e-3;
const LENS_SIDES: u32 = 32;
/// Bytes, about, of a part built and of a beam's lens, against the budget.
const PART: usize = 256;
const LENS: usize = 2048;

/// GDTF's `(x, y, z)` as housing space's `(x, z, -y)`.
const HOUSING_FROM_GDTF: DMat3 = DMat3::from_cols(DVec3::X, DVec3::NEG_Z, DVec3::Y);

/// Every kind of geometry that is a part with a place and nothing Luma must
/// model to draw and aim the head. `Laser` is not here: it is light this crate
/// does not read.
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

/// The tree under a mode's top geometry, parents first. A `GeometryReference`
/// is the geometry it names, under its own name and at its own place.
pub struct Tree<'a, 'i> {
    parts: Vec<Part<'a, 'i>>,
    /// Every use of a top level geometry, the mode's own first.
    uses: Vec<Use>,
    /// The parts with a name, by the name a channel links to.
    named: BTreeMap<&'a str, Vec<usize>>,
    /// The first reference, which a mode of one address may not have.
    reference: Option<Refused>,
    /// The first thing that cannot be drawn or aimed. The channels have their
    /// places all the same.
    fault: Option<Refused>,
}

pub type TopLevel<'a, 'i> = BTreeMap<&'a str, Node<'a, 'i>>;

/// The geometries a mode or a reference can name.
pub fn top_level<'a, 'i>(fixture: Node<'a, 'i>) -> TopLevel<'a, 'i> {
    let mut named = BTreeMap::new();
    for node in child(fixture, "Geometries")
        .into_iter()
        .flat_map(|all| all.children())
        .filter(Node::is_element)
    {
        named.entry(text(node, "Name")).or_insert(node);
    }
    named
}

struct Part<'a, 'i> {
    node: Node<'a, 'i>,
    name: &'a str,
    model: &'a str,
    parent: Option<usize>,
    /// Its place in [`Tree::uses`].
    used: usize,
    local: DMat4,
    /// Its frame in the fixture's GDTF space, with every axis at 0.
    world: DMat4,
}

impl<'a, 'i> Tree<'a, 'i> {
    pub fn read(geometries: &TopLevel<'a, 'i>, top: &str) -> Result<Self, Refused> {
        let find = |name: &str| {
            let found = geometries.get(name).copied();
            found.ok_or_else(|| Refused(format!("no top level geometry {name:?}")))
        };
        let mut tree = Self {
            parts: Vec::new(),
            uses: vec![Use::Own],
            named: BTreeMap::new(),
            reference: None,
            fault: None,
        };
        let top = find(top)?;
        tree.add(top, top, None, 0)?;
        let (mut next, mut repeated) = (0, 0);
        while let Some(&Part { node, used, .. }) = tree.parts.get(next) {
            for node in node.children() {
                if used > 0 {
                    repeated += 1 + node.attributes().len();
                }
                // A geometry that references itself ends here or at the parts.
                if repeated > MAX_REPEATED {
                    return refuse("too many geometries");
                }
                if node.has_tag_name("GeometryReference") {
                    let (own, target) = (name(node, "Name")?, name(node, "Geometry")?);
                    tree.reference.get_or_insert_with(|| unsupported(node));
                    tree.uses.push(tree.uses[used].through(node)?);
                    let target = find(target)
                        .map_err(|why| Refused(format!("GeometryReference {own:?}: {why}")))?;
                    repeated += target.attributes().len();
                    tree.add(node, target, Some(next), tree.uses.len() - 1)?;
                } else {
                    tree.add(node, node, Some(next), used)?;
                }
            }
            next += 1;
        }
        Ok(tree)
    }

    /// Adds the geometry `node` where `placed` is: itself, or the reference to
    /// it.
    fn add(
        &mut self,
        placed: Node<'a, 'i>,
        node: Node<'a, 'i>,
        parent: Option<usize>,
        used: usize,
    ) -> Result<(), Refused> {
        let tag = node.tag_name().name();
        if tag == "GeometryReference" {
            return Err(unsupported(node));
        }
        if tag != "Laser" && !PARTS.contains(&tag) {
            return Ok(());
        }
        if self.parts.len() == MAX_GEOMETRIES {
            return refuse("too many geometries");
        }
        let link = name(node, "Name")?;
        let part = (|| {
            if tag == "Laser" {
                return Err(unsupported(node));
            }
            // The specification does not say which of the two places it.
            if placed != node && !position(node)?.abs_diff_eq(DMat4::IDENTITY, 1e-6) {
                return refuse(format!(
                    "{link:?} is referenced and has a Position of its own"
                ));
            }
            let model = match name(placed, "Model")? {
                "" => name(node, "Model")?,
                model => model,
            };
            Ok((position(placed)?, name(placed, "Name")?, model))
        })();
        let (local, name, model) = part.unwrap_or_else(|why| {
            self.fault.get_or_insert(why);
            (DMat4::IDENTITY, "", "")
        });
        let named = self.named.entry(link).or_default();
        named.push(self.parts.len());
        self.parts.push(Part {
            node,
            name,
            model,
            parent,
            used,
            local,
            world: parent.map_or(local, |p| self.parts[p].world * local),
        });
        Ok(())
    }

    /// Refuses a tree with a part Luma cannot draw or aim and, for a mode of
    /// one address (`single`), any reference.
    pub fn drawable(&self, single: bool) -> Result<(), Refused> {
        let reference = self.reference.as_ref().filter(|_| single);
        reference
            .or(self.fault.as_ref())
            .map_or(Ok(()), |why| Err(why.clone()))
    }

    /// A channel can name several instances of one geometry, never
    /// two different geometries that happen to have the same name.
    pub fn named(&self, name: &str) -> Result<&[usize], Refused> {
        let Some(parts) = self.named.get(name) else {
            return refuse(format!("no geometry {name:?} in this mode"));
        };
        let source = self.parts[parts[0]].node;
        if parts.iter().any(|&i| self.parts[i].node != source) {
            return refuse(format!("two geometries are named {name:?}"));
        }
        Ok(parts)
    }

    pub fn used(&self, part: usize) -> &Use {
        &self.uses[self.parts[part].used]
    }

    pub fn find(&self, name: &str) -> Result<usize, Refused> {
        match self.named(name)? {
            [part] => Ok(*part),
            _ => refuse(format!("geometry {name:?} is used more than once")),
        }
    }

    /// The nodes [`Rig::build`] makes of each `Axis` a channel calls by one of
    /// `links`.
    pub fn axes(&self, links: &BTreeSet<&str>) -> Vec<usize> {
        let found = self.parts.iter().enumerate().filter(|(_, part)| {
            part.node.has_tag_name("Axis") && links.contains(text(part.node, "Name"))
        });
        found.map(|(i, _)| i + 1).collect()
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

    /// The beams depth first, so that those under any part are a run of cells.
    fn beams(&self) -> Vec<usize> {
        // Every part comes after its parent.
        let above = |i: usize| self.parts[i].parent.map(|parent| (i, parent));
        let mut sizes = vec![1; self.parts.len()];
        for (i, parent) in (0..self.parts.len()).rev().filter_map(above) {
            sizes[parent] += sizes[i];
        }
        let mut order = vec![0; self.parts.len()];
        let mut next = vec![1; self.parts.len()];
        for (i, parent) in (0..self.parts.len()).filter_map(above) {
            order[i] = next[parent];
            next[parent] += sizes[i];
            next[i] = order[i] + 1;
        }
        let mut beams: Vec<usize> = (0..self.parts.len())
            .filter(|&i| self.parts[i].node.has_tag_name("Beam"))
            .collect();
        beams.sort_by_key(|&i| order[i]);
        beams
    }

    /// About the bytes the tree takes built, which each mode does anew.
    pub fn weight(&self) -> usize {
        let part = |p: &Part| {
            let lens = if p.node.has_tag_name("Beam") { LENS } else { 0 };
            PART + 2 * p.name.len() + p.model.len() + lens
        };
        self.parts.iter().map(part).sum()
    }

    fn faces_down(&self, part: usize) -> bool {
        self.parts[part].world.z_axis.truncate().dot(DVec3::Z) >= ALIGNED
    }

    pub fn note_models(&self, notes: &mut Vec<Note>) {
        let modelled = self
            .parts
            .iter()
            .enumerate()
            .filter(|(_, p)| !p.model.is_empty());
        notes.extend(modelled.map(|(i, p)| Note::Undrawn {
            // The parts follow the housing root (Rig::build).
            node: i + 1,
            geometry: p.name.into(),
            model: p.model.into(),
        }));
    }
}

fn unsupported(node: Node) -> Refused {
    let tag = node.tag_name().name();
    match name(node, "Name") {
        Ok(link) => Refused(format!("{tag} {link:?} is not supported")),
        Err(why) => why,
    }
}

/// A moving head or an array of fixed beams in its [`Tree`].
pub struct Rig {
    axes: Option<[Axis; 2]>,
    lenses: Vec<usize>,
    /// For every part, the first and last cell on it or under it.
    cells: Vec<Option<[u32; 2]>>,
    /// The optics of each lens.
    pub beams: Vec<Beam>,
}

#[derive(Clone, Copy)]
pub struct Axis {
    part: usize,
    /// What turns a GDTF angle of this axis into Luma's: `1` or `-1`.
    pub sense: f64,
}

impl Rig {
    pub fn axis(&self, index: usize) -> Result<Axis, Refused> {
        self.axes
            .map(|axes| axes[index])
            .ok_or_else(|| Refused("position channel on a fixed light".into()))
    }

    /// Beams that face down. In a mode of one address (`single`) only on the
    /// root itself.
    pub fn fixed(tree: &Tree, single: bool) -> Result<Self, Refused> {
        let lenses = tree.beams();
        if !lenses.iter().all(|&i| tree.faces_down(i)) {
            return refuse("fixed beams must face down");
        }
        if single && lenses.iter().any(|&i| tree.parts[i].parent != Some(0)) {
            return refuse("fixed beams must be attached to the root");
        }
        let rig = Self::new(tree, None, lenses)?;
        if single && rig.beams.iter().any(|beam| *beam != rig.beams[0]) {
            return refuse("fixed beams have different optics");
        }
        Ok(rig)
    }

    fn new(tree: &Tree, axes: Option<[Axis; 2]>, lenses: Vec<usize>) -> Result<Self, Refused> {
        if lenses.is_empty() {
            return refuse("no Beam");
        }
        if lenses.len() > 512 {
            return refuse("more than 512 beams");
        }
        let optics = lenses.iter().map(|&lens| beam(tree.parts[lens].node));
        let beams = optics.collect::<Result<_, _>>()?;
        let mut cells: Vec<Option<[u32; 2]>> = vec![None; tree.parts.len()];
        for (cell, &lens) in (0..).zip(&lenses) {
            let mut part = Some(lens);
            while let Some(i) = part {
                let [first, _] = cells[i].unwrap_or([cell; 2]);
                cells[i] = Some([first, cell]);
                part = tree.parts[i].parent;
            }
        }
        Ok(Self {
            axes,
            lenses,
            cells,
            beams,
        })
    }

    /// The cells a channel on `part` drives: those of the beams on it or under
    /// it. `None` is all of them.
    pub fn cell(&self, part: usize) -> Result<Option<CellRef>, Refused> {
        match self.cells[part] {
            Some([0, last]) if last as usize + 1 == self.lenses.len() => Ok(None),
            Some([first, last]) if first == last => Ok(Some(CellRef::One(first))),
            Some(span) => Ok(Some(CellRef::Span(span))),
            // Whatever lights the one beam of a head is its own.
            None if self.axes.is_some() && self.lenses.len() == 1 => Ok(None),
            None => refuse("a channel must address a beam or what carries one"),
        }
    }

    /// How many cells a [`Self::cell`] is.
    pub fn lit_by(&self, cell: Option<CellRef>) -> usize {
        cell.map(CellRef::span)
            .map_or(self.lenses.len(), |[first, last]| {
                (last - first) as usize + 1
            })
    }

    /// The head the parts `pan` and `tilt` turn. Luma aims every head
    /// as one that hangs straight, pans about the vertical and tilts about the
    /// horizontal through the point it pans over, and this refuses any other.
    /// A mode of one address (`single`) has one beam.
    pub fn find(tree: &Tree, pan: usize, tilt: usize, single: bool) -> Result<Self, Refused> {
        for part in [pan, tilt].map(|i| &tree.parts[i]) {
            if !part.node.has_tag_name("Axis") {
                return refuse(format!("{:?} turns but is not an Axis", part.name));
            }
        }
        let lenses = tree.beams();
        if single && lenses.len() > 1 {
            return refuse("more than one Beam");
        }
        if !tree.carries(pan, tilt) || !lenses.iter().all(|&lens| tree.carries(tilt, lens)) {
            return refuse("the beam is not on a tilt axis on a pan axis");
        }
        let [p, t] = [pan, tilt].map(|i| tree.parts[i].world);
        let sense = |axis: DVec3, luma: DVec3, what: &str| match axis.dot(luma) {
            along if along > ALIGNED => Ok(1.0),
            along if along < -ALIGNED => Ok(-1.0),
            _ => refuse(format!("the {what} axis is not square to the base")),
        };
        if !lenses.iter().all(|&lens| tree.faces_down(lens)) {
            return refuse("the beam does not leave straight down at rest");
        }
        if (p.w_axis - t.w_axis).truncate().truncate().length() > ON_AXIS {
            return refuse("the tilt axis is off the pan axis");
        }
        let axes = [
            Axis {
                part: pan,
                sense: sense(p.z_axis.truncate(), DVec3::Z, "pan")?,
            },
            Axis {
                part: tilt,
                sense: sense(t.x_axis.truncate(), DVec3::NEG_X, "tilt")?,
            },
        ];
        Self::new(tree, Some(axes), lenses)
    }

    /// The build, and the middle of the base plate in its space. `travel` is
    /// pan's and tilt's, in Luma's degrees.
    pub fn build(&self, tree: &Tree, travel: [[f32; 2]; 2]) -> (Built, Vec3) {
        let pivot = self.axes.map_or(DVec3::ZERO, |[_, tilt]| {
            HOUSING_FROM_GDTF * tree.parts[tilt.part].world.w_axis.truncate()
        });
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
                joint: self
                    .axes
                    .and_then(|axes| axes.iter().position(|a| a.part == i)),
                element: None,
            }
        }));
        let joints = match self.axes {
            Some([pan, tilt]) => vec![
                joint(JointKind::Pan, pan, DVec3::Z, travel[0]),
                joint(JointKind::Tilt, tilt, DVec3::X, travel[1]),
            ],
            None => Vec::new(),
        };
        let mut cells = Vec::new();
        let mut heads = Vec::new();
        let mut sources = Vec::new();
        for ((index, &part), beam) in (0_u32..).zip(&self.lenses).zip(&self.beams) {
            let lens = node(part);
            #[allow(clippy::cast_possible_truncation)]
            let radius = beam.radius as f32;
            let size = [2.0 * radius; 2];
            nodes[lens].meshes.push(disc(radius, index));
            cells.push(Cell {
                index,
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
            });
            heads.push(Head {
                node: lens,
                lens_centre: Vec3::ZERO,
                beam: Vec3::NEG_Z,
                size,
                round: true,
            });
            sources.push(Source {
                node: lens,
                position: Vec3::ZERO,
                cells: vec![index],
            });
        }
        let built = Built {
            nodes,
            joints,
            cells,
            heads,
            sources,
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
fn disc(radius: f32, index: u32) -> Mesh {
    let rim = (0..LENS_SIDES).map(|i| {
        let (y, x) = (i as f32 / LENS_SIDES as f32 * std::f32::consts::TAU).sin_cos();
        [x * radius, y * radius, 0.0]
    });
    let positions: Vec<[f32; 3]> = std::iter::once([0.0; 3]).chain(rim).collect();
    Mesh {
        material: MaterialSlot::Emitter,
        cell: Some(index),
        normals: vec![Vec3::NEG_Z.to_array(); positions.len()],
        positions,
        indices: (0..LENS_SIDES)
            .flat_map(|i| [0, (i + 1) % LENS_SIDES + 1, i + 1])
            .collect(),
        pattern: None,
        uvs: Vec::new(),
    }
}
