//! What an MVR scene would be on Luma's stage, worked out from the file alone:
//! nothing is stored, and the scene's own geometry stays in the [`Mvr`], where
//! [`models`] makes of it what each node draws.
//!
//! MVR is right-handed, Z-up and in millimetres; the stage is Y-up and in
//! metres, and `(x, y, z)` of one is `(-x, z, y) / 1000` of the other. A group's
//! frame is its object's frame in those axes, so a group the scene does not
//! turn is not turned. What has a body is half a turn about the vertical from
//! that, which is how a model stands in a piece and a housing in a fixture
//! ([`luma_fixture`]). A light's frame is also at the point its housing is built
//! around, which is not the base plate MVR places.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use glam::{DAffine3, DMat3, DMat4, DVec3};
use luma_mvr::{Matrix, Mvr, Object};
use luma_scene::definition::{Hold, LinkError};
use luma_scene::patch::{BlockId, Blocks, Footprint, Occupancy, MAX_UNIVERSE};
use luma_scene::venue::LocalTransform;
use sha2::{Digest, Sha256};

use crate::fixtures::gdtf;
use crate::models::fixtures::FixtureDefinition;
use crate::models::venue_graph::NodeRole;

pub mod models;

/// GDTF files read for one scene. A big show has a few dozen.
const MAX_GDTFS: usize = 256;
/// The files themselves, uncompressed from the MVR.
const MAX_GDTF_BYTES: u64 = 512 << 20;
/// Bytes one scene's definitions may hold together, models included.
const MAX_HELD: usize = 1 << 30;

pub struct Plan<'a> {
    /// One per [`Mvr::objects`], in that order: a parent comes first.
    pub nodes: Vec<Node<'a>>,
    /// Each GDTF mode the scene's fixtures are in, once, by the id
    /// `<sha256 of the GDTF>/<mode>`. What of it Luma does not act on is in
    /// its import's notes.
    pub definitions: BTreeMap<String, FixtureDefinition>,
    /// Original bytes of each readable GDTF, including unsupported modes.
    pub files: BTreeMap<String, Vec<u8>>,
}

pub struct Node<'a> {
    pub object: &'a Object,
    /// From the parent's frame, or from the venue's for an object with none.
    pub local: LocalTransform,
    /// The geometry of the parent that `local` is from instead.
    pub geometry: Option<String>,
    /// The object's own space as the file has it (Z-up, millimetres) in this
    /// node's frame. Its models are made through this: it holds whatever
    /// scale, shear or mirror the scene gives the object and its parents,
    /// none of which `local` can.
    pub from_mvr: DAffine3,
    /// `None` for anything but a `Fixture`.
    pub fixture: Option<Fixture>,
    pub role: Option<NodeRole>,
    pub warnings: Vec<Warning>,
}

pub struct Fixture {
    /// The id in [`Plan::definitions`].
    pub definition: Option<String>,
    /// Slots reserved even for a fixture Luma cannot drive.
    pub channels: usize,
    pub patch: Option<Blocks>,
    /// The focus point it is aimed at, as an index into [`Plan::nodes`].
    pub focus: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Warning {
    /// Why no definition could be made of the fixture's GDTF.
    Unresolved(String),
    Unpatched,
    /// The footprint does not fit at this absolute address.
    BadAddress(u32),
    /// Another fixture already claims channels at this absolute address.
    Overlap(u32),
    /// Addresses outside the mode's known breaks were ignored.
    ExtraAddresses,
    /// Duplicate break identifiers or overlapping addresses within the light.
    ConflictingBreaks,
    /// Some of the fixture's breaks have no address.
    PartialPatch,
    /// The file used the GDTF numbers directly. Export starts at zero.
    RenumberedBreaks,
    /// This fixture uses another fixture's console number.
    Multipatch,
    /// The link names no independently numbered fixture.
    BrokenMultipatch,
    /// Mounted on this geometry of its parent's GDTF, which cannot be found:
    /// it is placed as if from the parent itself.
    ChildPosition(String, LinkError),
    /// Mounted on this geometry of its parent's GDTF, which the parent's
    /// motors turn. It is placed where that rests and does not follow.
    Rides(String),
    /// The scene scales, shears or mirrors it; a light is drawn without.
    NotRigid,
    /// It is aimed at this, which is not a focus point of the scene.
    NoFocus(String),
    /// An object of this kind, which is scenery like any other here.
    Scenery(String),
    /// Its id in the file is not a UUID, so it goes by another from here on.
    NewId,
    /// What the file says of it under this name has no place in a venue.
    Ignored(String),
}

impl Node<'_> {
    /// Only a fixture with a definition draws its housing from the GDTF.
    pub fn has_definition(&self) -> bool {
        self.fixture
            .as_ref()
            .is_some_and(|f| f.definition.is_some())
    }

    /// What to call it to a person.
    #[must_use]
    pub fn name(&self) -> String {
        match self.object.name.as_str() {
            "" => format!("unnamed {}", self.object.kind),
            name => name.to_owned(),
        }
    }
}

/// Reads each GDTF the fixtures name, once. One past the limits of a scene is
/// [`Warning::Unresolved`].
///
/// # Errors
/// An object lands too far from its parent to be placed.
pub fn plan(mvr: &Mvr) -> Result<Plan<'_>, String> {
    let Definitions {
        definitions,
        ids,
        files,
    } = define(mvr, MAX_HELD)?;
    let mut nodes: Vec<Node> = Vec::new();
    let numbered: BTreeSet<_> = mvr
        .objects()
        .iter()
        .filter(|object| object.kind == "Fixture" && object.multipatch.is_none())
        .map(|object| object.uuid.to_ascii_lowercase())
        .collect();
    // Each node's placement in the file's world and on the stage.
    let mut placed: Vec<(DAffine3, DAffine3)> = Vec::new();

    let points: HashMap<String, usize> = mvr
        .objects()
        .iter()
        .enumerate()
        .filter(|(_, object)| role(object) == Some(NodeRole::FocusPoint))
        .map(|(index, object)| (object.uuid.to_ascii_lowercase(), index))
        .collect();

    for object in mvr.objects() {
        let mut warnings = Vec::new();
        let (mut parent_world, mut parent_pose) = object
            .parent
            .map_or((DAffine3::IDENTITY, DAffine3::IDENTITY), |p| placed[p]);
        let mut geometry = None;
        // Only a fixture and a truss may say so. Anything else stands where
        // its matrix has it from the parent itself.
        if let Some(link) = object.child_position.as_deref() {
            let parent = object
                .parent
                .and_then(|p| nodes[p].fixture.as_ref())
                .filter(|_| matches!(object.kind.as_str(), "Fixture" | "Truss"));
            if let Some(parent) = parent {
                let (hold, base_plate) = hold(parent, &definitions, link);
                // The stage's housing axes from the file's, at the base plate.
                let housing = DAffine3::from_mat3(HALF_TURN) * stage_from_mvr();
                let frame = DAffine3::from_mat4(hold.frame);
                let from_base = DAffine3::from_translation(-base_plate) * frame;
                parent_world = parent_world * housing.inverse() * from_base * housing;
                parent_pose *= frame;
                geometry = Some(link.to_owned());
                warnings.extend(match hold.missing {
                    Some(why) => Some(Warning::ChildPosition(link.to_owned(), why)),
                    None => hold.moves.then(|| Warning::Rides(link.to_owned())),
                });
            } else {
                warnings.push(Warning::Ignored("ChildPosition".into()));
            }
        }
        let world = parent_world * affine(&object.matrix);

        let turn = rotation(world.matrix3);
        let axes = stage_from_mvr();
        let unit_axes = axes.matrix3 * 1000.0;
        let mut pose = DAffine3::from_mat3_translation(
            unit_axes * turn * unit_axes.transpose(),
            axes.transform_point3(world.translation),
        );
        let is_fixture = object.kind == "Fixture";
        let role = role(object);
        // A role turns an object with nothing drawn too, so that it goes out
        // as it came in whether or not its models could be read.
        if is_fixture || role.is_some() || !object.geometry.is_empty() {
            pose *= DAffine3::from_mat3(HALF_TURN);
        }

        let fixture = is_fixture.then(|| {
            let mode = named(object).map(|name| &ids[&name]);
            let channels = mode
                .as_ref()
                .map_or(0, |m| m.breaks.iter().map(|(_, width)| width).sum());
            let definition = mode
                .and_then(|m| m.definition.clone())
                .map_err(|why| warnings.push(Warning::Unresolved(why)))
                .ok();
            let found = definition.as_ref().map(|id| &definitions[id]);
            if let Some(parent) = &object.multipatch {
                warnings.push(if numbered.contains(&parent.to_ascii_lowercase()) {
                    Warning::Multipatch
                } else {
                    Warning::BrokenMultipatch
                });
            }
            if found.is_some() {
                let base_plate = found
                    .and_then(|d| d.library.as_ref()?.import.as_ref())
                    .map_or(DVec3::ZERO, |import| import.drawn.base_plate.as_dvec3());
                pose *= DAffine3::from_translation(-base_plate);
            }
            let focus = object.focus.as_ref().and_then(|uuid| {
                let point = points.get(&uuid.to_ascii_lowercase()).copied();
                if point.is_none() {
                    warnings.push(Warning::NoFocus(uuid.clone()));
                }
                point
            });
            Fixture {
                definition,
                channels,
                patch: None,
                focus,
            }
        });

        let has_definition = fixture
            .as_ref()
            .is_some_and(|f: &Fixture| f.definition.is_some());
        let rigid = (turn.transpose() * world.matrix3).abs_diff_eq(DMat3::IDENTITY, 1e-3);
        if has_definition && !rigid {
            warnings.push(Warning::NotRigid);
        }
        if role.is_none()
            && !matches!(
                object.kind.as_str(),
                "Layer" | "GroupObject" | "SceneObject" | "Fixture"
            )
        {
            warnings.push(Warning::Scenery(object.kind.clone()));
        }
        warnings.extend(ignored(object, has_definition).map(Warning::Ignored));

        let local = LocalTransform::from_matrix(DMat4::from(parent_pose.inverse() * pose))
            .map_err(|why| format!("{} {}: {why}", object.kind, object.uuid))?;
        placed.push((world, pose));
        nodes.push(Node {
            object,
            local,
            geometry,
            from_mvr: pose.inverse() * axes * world,
            fixture,
            role,
            warnings,
        });
    }
    // Numbered lights have first claim, regardless of scene order.
    let mut patched = Occupancy::of([]);
    for linked in [false, true] {
        for node in &mut nodes {
            if node.object.multipatch.is_some() != linked {
                continue;
            }
            let Some(light) = &mut node.fixture else {
                continue;
            };
            let Ok(name) = named(node.object) else {
                continue;
            };
            light.patch = patch(node.object, &ids[&name], &mut patched, &mut node.warnings);
        }
    }
    Ok(Plan {
        nodes,
        definitions,
        files,
    })
}

fn role(object: &Object) -> Option<NodeRole> {
    match object.kind.as_str() {
        "Truss" => Some(NodeRole::Truss),
        "VideoScreen" => Some(NodeRole::VideoScreen),
        "FocusPoint" => Some(NodeRole::FocusPoint),
        _ => None,
    }
}

/// What a child linked to `link` hangs from on `parent`, and the parent's base
/// plate, both from the parent's housing.
fn hold(
    parent: &Fixture,
    definitions: &BTreeMap<String, FixtureDefinition>,
    link: &str,
) -> (Hold, DVec3) {
    let library = parent
        .definition
        .as_ref()
        .and_then(|id| definitions[id].library.as_ref());
    library
        .and_then(|library| Some((&library.built, &library.import.as_ref()?.drawn)))
        .map_or((Hold::UNREAD, DVec3::ZERO), |(built, drawn)| {
            let hold = drawn.hold(built, link, [0.0; 2]);
            (hold, drawn.base_plate.as_dvec3())
        })
}

/// What `object` says that a venue has no place for, by the file's names.
fn ignored(object: &Object, has_definition: bool) -> impl Iterator<Item = String> + '_ {
    let more = [
        (
            "FixtureID",
            (object.kind != "Fixture" || object.multipatch.is_some())
                && object.fixture_id.is_some(),
        ),
        (
            "DMXInvertPan",
            object.kind != "Fixture" && object.invert_pan,
        ),
        (
            "DMXInvertTilt",
            object.kind != "Fixture" && object.invert_tilt,
        ),
        (
            "multipatch",
            object.kind != "Fixture" && object.multipatch.is_some(),
        ),
        ("Position", object.position.is_some()),
        ("Focus", object.kind != "Fixture" && object.focus.is_some()),
        // A light is drawn from its GDTF.
        ("Geometries", has_definition && !object.geometry.is_empty()),
        (
            "GDTFSpec",
            object.kind != "Fixture" && object.gdtf_spec.is_some(),
        ),
    ];
    let more = more.into_iter().filter(|(_, says)| *says);
    let more = more.map(|(name, _)| name.to_owned());
    object.ignored.iter().cloned().chain(more)
}

/// Between an MVR object's frame and the model or housing that stands in it.
pub(crate) const HALF_TURN: DMat3 = DMat3::from_cols(DVec3::NEG_X, DVec3::Y, DVec3::NEG_Z);

/// The stage from the file's world.
pub(crate) fn stage_from_mvr() -> DAffine3 {
    DAffine3::from_cols(
        DVec3::NEG_X / 1000.0,
        DVec3::Z / 1000.0,
        DVec3::Y / 1000.0,
        DVec3::ZERO,
    )
}

fn affine(matrix: &Matrix) -> DAffine3 {
    let [u, v, w, o] = matrix.0.map(DVec3::from_array);
    DAffine3::from_cols(u, v, w, o)
}

/// The rotation in what `linear` does: its Z exactly, which a fixture's beam
/// leaves along, then its X as nearly as that allows. Scale, shear and mirror
/// are what is left over.
fn rotation(linear: DMat3) -> DMat3 {
    let z = linear
        .z_axis
        .try_normalize()
        .or_else(|| linear.x_axis.cross(linear.y_axis).try_normalize())
        .unwrap_or(DVec3::Z);
    let x = linear.x_axis.reject_from_normalized(z);
    let x = if x.length() > 1e-9 * linear.x_axis.length() {
        x.normalize()
    } else {
        linear
            .y_axis
            .cross(z)
            .try_normalize()
            .unwrap_or_else(|| z.any_orthonormal_vector())
    };
    DMat3::from_cols(x, z.cross(x), z)
}

/// The GDTF and the mode in it that a fixture names.
fn named(object: &Object) -> Result<(&str, &str), String> {
    let spec = object.gdtf_spec.as_deref().ok_or("it names no GDTF")?;
    let mode = object.gdtf_mode.as_deref().ok_or("it names no mode")?;
    Ok((spec, mode))
}

struct Mode {
    definition: Result<String, String>,
    /// Zero-based break number and slot count, in ascending order.
    breaks: Vec<(u32, usize)>,
}

#[derive(Default)]
struct Definitions<'a> {
    definitions: BTreeMap<String, FixtureDefinition>,
    ids: HashMap<(&'a str, &'a str), Mode>,
    files: BTreeMap<String, Vec<u8>>,
}

/// Resolve the file name once. Some writers leave off the extension.
/// Bound the raw files together and decode one at a time.
fn define(mvr: &Mvr, mut left: usize) -> Result<Definitions<'_>, String> {
    let names = mvr.file_names().map_err(|e| e.to_string())?;
    let names: BTreeSet<_> = names.iter().map(String::as_str).collect();
    let mut wanted = BTreeMap::<_, BTreeSet<_>>::new();
    for fixture in mvr.objects().iter().filter(|o| o.kind == "Fixture") {
        let Some(spec) = fixture.gdtf_spec.as_deref() else {
            continue;
        };
        let name = if names.contains(spec) {
            spec.to_owned()
        } else {
            format!("{spec}.gdtf")
        };
        let modes = wanted.entry(name).or_default();
        if let Some(mode) = fixture.gdtf_mode.as_deref() {
            modes.insert((spec, mode));
        }
    }
    let mut raw = mvr
        .files(|name| wanted.contains_key(name), MAX_GDTF_BYTES)
        .map_err(|e| e.to_string())?;
    let full = || "the scene's fixture types are too many or too large".to_string();
    let mut out = Definitions::default();
    for (i, (name, modes)) in wanted.into_iter().enumerate() {
        let mut file = if i < MAX_GDTFS {
            raw.remove(&name)
                .ok_or_else(|| format!("{name} is missing"))
                .and_then(|bytes| {
                    let file =
                        gdtf::File::read_breaks(&bytes).map_err(|why| format!("{name}: {why}"))?;
                    let hash = format!("{:x}", Sha256::digest(&bytes));
                    out.files.insert(name, bytes);
                    Ok((hash, file))
                })
        } else {
            Err(full())
        };
        let mut counted = BTreeSet::new();
        for (spec, mode) in modes {
            let id = file
                .as_mut()
                .map_err(|why| why.clone())
                .and_then(|(hash, file)| {
                    if left == 0 {
                        return Err(full());
                    }
                    let definition = gdtf::definition(file, hash, mode)?;
                    left = left.saturating_sub(gdtf::held(&definition, &mut counted));
                    if left == 0 {
                        return Err(full());
                    }
                    let id = format!("{hash}/{mode}");
                    out.definitions.insert(id.clone(), definition);
                    Ok(id)
                });
            // Every fixture in the mode repeats it, and it quotes the file.
            let id = id.map_err(|why| why.chars().take(200).collect());
            // A missing housing or an unsupported beam arrangement need not
            // prevent a fixture reserving its channels. The single-address
            // reader can know a footprint even when a geometry is missing.
            let breaks = file
                .as_ref()
                .ok()
                .and_then(|(_, file)| file.mode(mode).ok())
                .map(|mode| match &mode.breaks {
                    Ok(layout) => layout
                        .as_slice()
                        .iter()
                        .map(|b| (b.patch(), b.footprint))
                        .collect(),
                    Err(_) => mode.footprint.into_iter().map(|width| (0, width)).collect(),
                })
                .unwrap_or_default();
            out.ids.insert(
                (spec, mode),
                Mode {
                    definition: id,
                    breaks,
                },
            );
        }
    }
    Ok(out)
}

/// Use the break identifiers, never the order of the addresses in the file.
/// Claim only after every addressed break fits, including against its peers.
fn patch(
    object: &Object,
    mode: &Mode,
    patched: &mut Occupancy,
    warnings: &mut Vec<Warning>,
) -> Option<Blocks> {
    if object.addresses.iter().all(|a| a.absolute == 0) {
        warnings.push(Warning::Unpatched);
        return None;
    }
    let layout = &mode.breaks;
    if layout.is_empty() {
        // Unknown modes already report why their addresses could not be used.
        if mode.definition.is_ok() {
            warnings.push(Warning::ExtraAddresses);
        }
        return None;
    }

    // Accept one-based exports only when the *whole* set matches and the
    // zero-based interpretation is impossible, including unaddressed slots.
    let mut addresses = object.addresses.clone();
    addresses.sort_by_key(|a| a.dmx_break);
    let one_based = addresses
        .iter()
        .map(|a| a.dmx_break)
        .eq(layout.iter().map(|(n, _)| n + 1));
    if one_based {
        warnings.push(Warning::RenumberedBreaks);
    }
    let mut blocks = Vec::new();
    let mut extra = false;
    for address in addresses.iter().filter(|a| a.absolute != 0) {
        let number = address.dmx_break - u32::from(one_based);
        let Some(&(_, width)) = layout.iter().find(|(n, _)| *n == number) else {
            extra = true;
            continue;
        };
        let first = address.absolute;
        let base = (first - 1) / 512 + 1;
        let slot = (first - 1) % 512 + 1;
        let at = u16::try_from(base)
            .ok()
            .filter(|&u| u <= MAX_UNIVERSE)
            .and_then(|u| Footprint::new(u, slot.try_into().ok()?, width.try_into().ok()?));
        let Some(at) = at else {
            warnings.push(Warning::BadAddress(first));
            return None;
        };
        if patched.conflict(&at).is_some() {
            warnings.push(Warning::Overlap(first));
            return None;
        }
        if blocks.len() == layout.len() {
            warnings.push(Warning::ConflictingBreaks);
            return None;
        }
        blocks.push((number, at));
    }
    if extra {
        warnings.push(Warning::ExtraAddresses);
    }
    if blocks.is_empty() {
        warnings.push(Warning::Unpatched);
        return None;
    }
    let Some(blocks) = Blocks::new(blocks) else {
        warnings.push(Warning::ConflictingBreaks);
        return None;
    };
    if blocks.as_slice().len() < layout.len() {
        warnings.push(Warning::PartialPatch);
    }
    for &(number, at) in blocks.as_slice() {
        patched.claim(at, BlockId::new(&object.uuid, number));
    }
    Some(blocks)
}

#[cfg(test)]
pub(crate) mod tests;
