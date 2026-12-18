//! What an MVR scene would be on Luma's stage, worked out from the file alone:
//! nothing is stored, and the scene's own geometry stays in the [`Mvr`].
//!
//! MVR is right-handed, Z-up and in millimetres; the stage is Y-up and in
//! metres, and `(x, y, z)` of one is `(-x, z, y) / 1000` of the other. A node's
//! frame is its object's frame in those axes, so an object the scene does not
//! turn is not turned. A fixture's is its housing's ([`luma_fixture`]) instead:
//! half a turn about the vertical from that, at the point the housing is built
//! around, which is not the base plate MVR places.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::mem::size_of_val;
use std::sync::Arc;

use glam::{DAffine3, DMat3, DMat4, DVec3};
use luma_mvr::{Matrix, Mvr, Object};
use luma_scene::mesh::Glb;
use luma_scene::patch::{Footprint, Occupancy, MAX_UNIVERSE};
use luma_scene::venue::LocalTransform;
use sha2::{Digest, Sha256};

use crate::fixtures::gdtf;
use crate::models::fixtures::FixtureDefinition;

/// GDTF files read for one scene. A big show has a few dozen.
const MAX_GDTFS: usize = 256;
/// Bytes one scene's definitions may hold together, models included.
const MAX_HELD: usize = 1 << 30;

pub struct Plan<'a> {
    /// One per [`Mvr::objects`], in that order: a parent comes first.
    pub nodes: Vec<Node<'a>>,
    /// Each GDTF mode the scene's fixtures are in, once, by the id
    /// `<sha256 of the GDTF>/<mode>`. What of it Luma does not act on is in
    /// its import's notes.
    pub definitions: BTreeMap<String, FixtureDefinition>,
}

pub struct Node<'a> {
    pub object: &'a Object,
    /// From the parent's frame, or from the venue's for an object with none.
    pub local: LocalTransform,
    /// The object's own space as the file has it (Z-up, millimetres) in this
    /// node's frame. Its meshes are drawn through this: it holds whatever
    /// scale, shear or mirror the scene gives the object and its parents,
    /// none of which `local` can.
    pub from_mvr: DAffine3,
    /// `None` for anything but a `Fixture`.
    pub fixture: Option<Fixture>,
    pub warnings: Vec<Warning>,
}

pub struct Fixture {
    /// The id in [`Plan::definitions`]. `None` leaves the node at the base
    /// plate, there being no housing to say where it sits from there.
    pub definition: Option<String>,
    /// `None` without a definition, and for the reasons warned of.
    pub patch: Option<Footprint>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Warning {
    /// Why no definition could be made of the fixture's GDTF.
    Unresolved(String),
    Unpatched,
    /// The footprint does not fit at this absolute address.
    BadAddress(u32),
    /// A fixture earlier in the file has some of the channels from this
    /// absolute address, and Luma patches no two to one.
    Overlap(u32),
    /// Only the address of the lowest DMX break is patched.
    ExtraAddresses,
    /// One more body of another fixture, which Luma cannot drive with it.
    Multipatch,
    /// DMX pan or tilt is inverted, which Luma does not do.
    Inverted,
    /// Mounted on this geometry of its parent's GDTF, and placed as if from
    /// the parent itself.
    ChildPosition(String),
    /// The scene scales, shears or mirrors it; a fixture is drawn without.
    NotRigid,
    /// Luma hangs nothing from a fixture.
    ParentIsFixture,
}

impl Plan<'_> {
    /// The matrix that puts node `index` at `local`, for
    /// [`Mvr::with_matrices`]. Its scale, shear and mirroring are kept, and a
    /// node left where it was gets the file's own numbers back.
    ///
    /// `None` when its parent is scaled flat, so no matrix does.
    #[must_use]
    pub fn matrix(&self, index: usize, local: LocalTransform) -> Option<Matrix> {
        let node = &self.nodes[index];
        // A JSON round trip can change the last digit of a quaternion.
        // Preserve the source matrix for poses equal to a nanometre and a nanoradian.
        let local = local.matrix();
        if local.abs_diff_eq(node.local.matrix(), 1e-9) {
            return Some(node.object.matrix);
        }
        let parent = node
            .object
            .parent
            .map_or_else(stage_from_mvr, |p| self.nodes[p].from_mvr);
        let target = DAffine3::from_mat4(local) * node.from_mvr;
        if parent.matrix3.determinant() == 0.0 {
            return None;
        }
        let m = parent.inverse() * target;
        // A rotated, flattened parent can have a finite but unusable inverse.
        if !(parent * m).abs_diff_eq(target, 1e-9) {
            return None;
        }
        let columns = [
            m.matrix3.x_axis,
            m.matrix3.y_axis,
            m.matrix3.z_axis,
            m.translation,
        ];
        m.is_finite().then(|| Matrix(columns.map(|c| c.to_array())))
    }
}

/// Reads each GDTF the fixtures name, once. One past the limits of a scene is
/// [`Warning::Unresolved`].
///
/// # Errors
/// An object lands too far from its parent to be placed.
pub fn plan(mvr: &Mvr) -> Result<Plan<'_>, String> {
    let (definitions, ids) = define(mvr, MAX_HELD);
    let mut nodes: Vec<Node> = Vec::new();
    let mut patched = Occupancy::of([]);
    // Each node's placement in the file's world and on the stage.
    let mut placed: Vec<(DAffine3, DAffine3)> = Vec::new();

    for object in mvr.objects() {
        let mut warnings = Vec::new();
        let (parent_world, parent_pose) = object
            .parent
            .map_or((DAffine3::IDENTITY, DAffine3::IDENTITY), |p| placed[p]);
        let world = parent_world * affine(&object.matrix);

        let turn = rotation(world.matrix3);
        if !(turn.transpose() * world.matrix3).abs_diff_eq(DMat3::IDENTITY, 1e-3) {
            warnings.push(Warning::NotRigid);
        }
        let axes = stage_from_mvr();
        let unit_axes = axes.matrix3 * 1000.0;
        let mut pose = DAffine3::from_mat3_translation(
            unit_axes * turn * unit_axes.transpose(),
            axes.transform_point3(world.translation),
        );

        let fixture = (object.kind == "Fixture").then(|| {
            let definition = named(object)
                .and_then(|name| ids[&name].clone())
                .map_err(|why| warnings.push(Warning::Unresolved(why)))
                .ok();
            let found = definition.as_ref().map(|id| &definitions[id]);
            let base_plate = found
                .and_then(|d| d.library.as_ref()?.import.as_ref())
                .map_or(DVec3::ZERO, |import| import.drawn.base_plate.as_dvec3());
            pose = pose
                * DAffine3::from_mat3(DMat3::from_diagonal(DVec3::new(-1.0, 1.0, -1.0)))
                * DAffine3::from_translation(-base_plate);
            let channels = found.and_then(|d| Some(d.modes.first()?.channels.len()));
            let patch = patch(object, channels, &mut patched, &mut warnings);
            Fixture { definition, patch }
        });

        if object.invert_pan || object.invert_tilt {
            warnings.push(Warning::Inverted);
        }
        if let Some(geometry) = &object.child_position {
            warnings.push(Warning::ChildPosition(geometry.clone()));
        }
        if object.parent.is_some_and(|p| nodes[p].fixture.is_some()) {
            warnings.push(Warning::ParentIsFixture);
        }

        let local = LocalTransform::from_matrix(DMat4::from(parent_pose.inverse() * pose))
            .map_err(|why| format!("{} {}: {why}", object.kind, object.uuid))?;
        placed.push((world, pose));
        nodes.push(Node {
            object,
            local,
            from_mvr: pose.inverse() * axes * world,
            fixture,
            warnings,
        });
    }
    Ok(Plan { nodes, definitions })
}

/// The stage from the file's world.
fn stage_from_mvr() -> DAffine3 {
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
///
/// Turning `linear` turns the result with it, so a moved node's leftover is the
/// one it had, however often it is moved.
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
        z.any_orthonormal_vector()
    };
    DMat3::from_cols(x, z.cross(x), z)
}

/// The archive entry a fixture's `GDTFSpec` names.
pub(crate) fn gdtf_file(mvr: &Mvr, spec: &str) -> Result<Vec<u8>, luma_mvr::Error> {
    mvr.file(spec)
        .or_else(|e| mvr.file(&format!("{spec}.gdtf")).map_err(|_| e))
}

/// The GDTF and the mode in it that a fixture names.
fn named(object: &Object) -> Result<(&str, &str), String> {
    let spec = object.gdtf_spec.as_deref().ok_or("it names no GDTF")?;
    let mode = object.gdtf_mode.as_deref().ok_or("it names no mode")?;
    Ok((spec, mode))
}

/// The id of each named mode's definition, or why it has none.
type Ids<'a> = HashMap<(&'a str, &'a str), Result<String, String>>;

/// The definitions of the modes the fixtures name, holding about `left` bytes
/// together. One GDTF is open at a time, since it holds every mode it has.
fn define(mvr: &Mvr, mut left: usize) -> (BTreeMap<String, FixtureDefinition>, Ids<'_>) {
    let mut wanted = BTreeMap::<_, BTreeSet<_>>::new();
    let fixtures = mvr.objects().iter().filter(|o| o.kind == "Fixture");
    for (spec, mode) in fixtures.filter_map(|o| named(o).ok()) {
        wanted.entry(spec).or_default().insert(mode);
    }
    let full = || "the scene's fixture types are too many or too large".to_string();
    let mut definitions = BTreeMap::new();
    let mut ids = Ids::new();
    for (i, (spec, modes)) in wanted.into_iter().enumerate() {
        let mut file = if i < MAX_GDTFS && left > 0 {
            open(mvr, spec).map_err(|why| format!("{spec}: {why}"))
        } else {
            Err(full())
        };
        let mut counted = BTreeSet::new();
        for mode in modes {
            let id = file
                .as_mut()
                .map_err(|why| why.clone())
                .and_then(|(hash, file)| {
                    let definition = gdtf::definition(file, hash, mode)?;
                    left = left.saturating_sub(held(&definition, &mut counted));
                    if left == 0 {
                        return Err(full());
                    }
                    let id = format!("{hash}/{mode}");
                    definitions.insert(id.clone(), definition);
                    Ok(id)
                });
            // Every fixture in the mode repeats it, and it quotes the file.
            let id = id.map_err(|why| why.chars().take(200).collect());
            ids.insert((spec, mode), id);
        }
    }
    (definitions, ids)
}

/// The hash of a GDTF in the archive, and what it holds.
fn open(mvr: &Mvr, spec: &str) -> Result<(String, gdtf::File), String> {
    let data = gdtf_file(mvr, spec).map_err(|e| e.to_string())?;
    let file = gdtf::File::read(&data)?;
    Ok((format!("{:x}", Sha256::digest(&data)), file))
}

/// About how many bytes `definition` holds, but for the models in `counted`,
/// which the modes of a file share. The rest is taken at the length of what it
/// prints, which is everything else in it.
fn held(definition: &FixtureDefinition, counted: &mut BTreeSet<*const Glb>) -> usize {
    let import = definition.library.as_ref().and_then(|l| l.import.as_ref());
    let models = import.iter().flat_map(|i| &i.drawn.models);
    let models = models
        .filter(|m| counted.insert(Arc::as_ptr(&m.glb)))
        .map(|m| glb_bytes(&m.glb));
    format!("{definition:?}").len() + models.sum::<usize>()
}

fn glb_bytes(glb: &Glb) -> usize {
    let name = |name: &Option<String>| name.as_ref().map_or(0, String::len);
    let nodes = glb.nodes.iter().map(|n| size_of_val(n) + name(&n.name));
    let images = glb.images.iter().map(|i| i.rgba.len());
    let primitives = glb
        .primitives
        .iter()
        .map(|p| size_of_val(&*p.vertices) + size_of_val(&*p.indices) + name(&p.material_name));
    nodes.chain(images).chain(primitives).sum()
}

fn patch(
    object: &Object,
    channels: Option<usize>,
    patched: &mut Occupancy,
    warnings: &mut Vec<Warning>,
) -> Option<Footprint> {
    if object.multipatch.is_some() {
        warnings.push(Warning::Multipatch);
        return None;
    }
    // Address 0 is how a file says there is none.
    let mut addresses = object.addresses.clone();
    addresses.sort_by_key(|a| a.dmx_break);
    let mut addresses = addresses.iter().map(|a| a.absolute);
    let first = addresses.next().unwrap_or(0);
    if addresses.any(|a| a > 0) {
        warnings.push(Warning::ExtraAddresses);
    }
    if first == 0 {
        warnings.push(Warning::Unpatched);
        return None;
    }
    let channels = u16::try_from(channels?).ok()?;
    let footprint = u16::try_from((first - 1) / 512 + 1)
        .ok()
        .filter(|&universe| universe <= MAX_UNIVERSE)
        .and_then(|universe| {
            let address = u16::try_from((first - 1) % 512 + 1).ok()?;
            Footprint::new(universe, address, channels)
        });
    let Some(footprint) = footprint else {
        warnings.push(Warning::BadAddress(first));
        return None;
    };
    if patched.conflict(&footprint).is_some() {
        warnings.push(Warning::Overlap(first));
        return None;
    }
    patched.claim(footprint, &object.uuid);
    Some(footprint)
}

#[cfg(test)]
mod tests;
