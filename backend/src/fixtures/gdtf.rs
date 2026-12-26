//! A mode of a GDTF file as a [`FixtureDefinition`].
//!
//! [`luma_gdtf`] reads the file into the build and control a native fixture
//! has, and the library's lowering ([`super::library`]) does the rest, so an
//! imported head is posed, lit and sent by the same code as a native one.
//!
//! GDTF gives every mode its own geometry, and a definition has one build, so a
//! definition here is one mode of one file. The file's GLB models are decoded
//! here and drawn on the build's nodes.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use glam::{Mat4, Vec3, Vec3Swizzles, Vec4};
pub use luma_gdtf::Note;
use luma_gdtf::{Breaks, FixtureType};
use luma_scene::definition::{Imported, Model};
use luma_scene::mesh::import::{self, Budget, Omission};
use luma_scene::mesh::Glb;

use crate::fixtures::library::{lower_profile, Profile};
use crate::models::fixtures::FixtureDefinition;

/// What the models of one mode draw together, however many geometries share
/// one. [`Budget`] limits storage across all modes.
const MAX_DRAWS: usize = 1024;
const MAX_DRAWN_INDICES: usize = 2_000_000;
/// Metres from its geometry a scaled model may reach.
const MAX_REACH: f32 = 100.0;

/// What an imported mode has that a definition has no field for.
#[derive(Debug, Clone)]
pub struct Import {
    /// The base plate, the models and the optics the stage draws.
    pub drawn: Arc<Imported>,
    /// Where the mode's channels go: a channel's number in the definition is
    /// its index in the flat list of these. From [`File::read`] there is one,
    /// and the number is the offset from the fixture's address.
    pub breaks: Breaks,
    /// What in the mode Luma does not act on, to show whoever patches it.
    pub notes: Vec<Note>,
}

/// Charge each shared model once. For the smaller records, reserve a KiB each
/// for the record, its names and the corresponding entries in the light engine.
/// This estimate must not allocate another copy of the fixture to measure it.
pub(crate) fn held(definition: &FixtureDefinition, counted: &mut BTreeSet<*const Glb>) -> usize {
    let source = definition.library.as_ref().expect("a lowered GDTF mode");
    let import = source.import.as_ref().expect("an imported fixture");
    let built = &source.built;
    let records = 1
        + definition
            .channels
            .iter()
            .map(|c| 1 + c.capabilities.len())
            .sum::<usize>()
        + built.nodes.len()
        + built.cells.len()
        + built.sources.len()
        + import.notes.len()
        + import.drawn.models.len();
    let ranges = definition
        .channels
        .iter()
        .filter_map(|channel| channel.lowered.as_ref())
        .filter(|byte| byte.rank == 0)
        .map(|byte| size_of_val(&*byte.param.ranges));
    let models = import
        .drawn
        .models
        .iter()
        .filter(|m| counted.insert(Arc::as_ptr(&m.glb)))
        .map(|m| m.glb.bytes());
    records * 1024 + ranges.chain(models).sum::<usize>()
}

/// The modes of a file share both the decoded meshes and the cost of reading
/// them. Only decode a model when a supported mode actually refers to it.
pub struct File {
    fixture: FixtureType,
    budget: Budget,
    decoded: HashMap<String, Option<Decoded>>,
}

struct Decoded {
    asset: Arc<str>,
    glb: Arc<Glb>,
    local: Mat4,
    omitted: BTreeSet<Omission>,
    draws: usize,
    indices: usize,
}

impl File {
    /// For a caller that patches a fixture at one address: a mode that needs
    /// more has no definition.
    pub fn read(bytes: &[u8]) -> Result<Self, String> {
        Ok(Self::of(luma_gdtf::read(bytes).map_err(|e| e.to_string())?))
    }

    /// For a caller that gives every one of [`Import::breaks`] an address, and
    /// sends each channel from that of the break it is in. Modes at one
    /// address are read exactly as in [`Self::read`].
    pub fn read_breaks(bytes: &[u8]) -> Result<Self, String> {
        Ok(Self::of(
            luma_gdtf::read_placed(bytes).map_err(|e| e.to_string())?,
        ))
    }

    fn of(fixture: FixtureType) -> Self {
        Self {
            fixture,
            budget: Budget::fixture(),
            decoded: HashMap::new(),
        }
    }

    pub(crate) fn mode(&self, mode: &str) -> Result<&luma_gdtf::Mode, String> {
        let file = &self.fixture;
        let mut named = file.modes.iter().filter(|m| m.name == mode);
        match (named.next(), named.next()) {
            (Some(found), None) => Ok(found),
            (None, _) => Err(format!("{}: no mode {mode:?}", file.name)),
            (Some(_), Some(_)) => Err(format!("{}: two modes are named {mode:?}", file.name)),
        }
    }

    pub fn mode_names(&self) -> impl Iterator<Item = &str> {
        self.fixture.modes.iter().map(|m| m.name.as_str())
    }
}

/// `mode` of `source`, with the id `<key>/<mode>`. Decode off the UI thread.
/// Earlier modes have first claim on the shared model budget.
///
/// `key` names the file's bytes, such as their hash, and holds no `/`. The
/// file's own `FixtureTypeID` will not do: revisions of a fixture share it.
///
/// # Errors
/// The file has no such mode or two of them, or Luma cannot drive it.
pub fn definition(source: &mut File, key: &str, mode: &str) -> Result<FixtureDefinition, String> {
    let found = source.mode(mode)?;
    let refused = |why| format!("{} {mode:?}: {why}", source.fixture.name);
    let head = found.head.clone().map_err(refused)?;
    let breaks = found.breaks.clone().map_err(refused)?;
    let mut notes = head.notes;
    #[allow(clippy::cast_possible_truncation)]
    let angles = head
        .beams
        .iter()
        .map(|beam| beam.beam_angle as f32)
        .fold([f32::INFINITY, 0.0], |[lo, hi], angle| {
            [lo.min(angle), hi.max(angle)]
        });
    // Nobody measured a beam of no lumens, and so not the fixture either.
    let measured = head.beams.iter().all(|beam| beam.lumens > 0.0);
    #[allow(clippy::cast_possible_truncation)]
    let lumens = head.beams.iter().map(|beam| beam.lumens).sum::<f64>() as f32;
    let drawn = Arc::new(Imported {
        base_plate: head.base_plate,
        models: models(source, key, &mut notes),
        beams: head.beams,
        turned: head.turned,
    });
    let profile = Profile {
        id: format!("{key}/{mode}"),
        manufacturer: source.fixture.manufacturer.clone(),
        model: source.fixture.name.clone(),
        category: Some(
            if !head.built.joints.is_empty() {
                "moving_head"
            } else if head.built.cells.len() > 1 {
                "multi_head_array"
            } else {
                "static"
            }
            .into(),
        ),
        control: head.control,
        lumens: measured.then_some(lumens),
        beam: Some(angles),
        import: Some(Import {
            drawn,
            breaks,
            notes,
        }),
    };
    lower_profile(profile, head.built)
}

/// Puts each [`Note::Undrawn`] geometry's model on its node and drops the
/// note. A geometry whose model is not embedded, cannot be read or is past the
/// bounds keeps it, and draws its lens alone.
fn models(source: &mut File, key: &str, notes: &mut Vec<Note>) -> Vec<Model> {
    let File {
        fixture,
        budget,
        decoded,
    } = source;
    let (mut draws, mut indices) = (MAX_DRAWS, MAX_DRAWN_INDICES);
    let mut reported = BTreeSet::new();
    let mut placed = Vec::new();
    let mut kept = Vec::new();
    for note in std::mem::take(notes) {
        let Note::Undrawn { node, model, .. } = &note else {
            kept.push(note);
            continue;
        };
        let mesh = decoded.entry(model.clone()).or_insert_with(|| {
            let file = fixture.models.iter().find(|f| f.name == *model)?;
            decode(file, key, budget)
                .map_err(|why| log::warn!("model {model:?} is not drawn: {why}"))
                .ok()
        });
        let Some(mesh) = mesh
            .as_ref()
            .filter(|m| m.draws <= draws && m.indices <= indices)
        else {
            kept.push(note);
            continue;
        };
        draws -= mesh.draws;
        indices -= mesh.indices;
        // Light goes through a piece's glass and not through a fixture's.
        let mut parts = mesh.glb.primitives.iter();
        let glazed = parts.any(|part| part.material.glass.is_some());
        let omitted = mesh.omitted.iter().map(ToString::to_string);
        let omitted = omitted.chain(glazed.then(|| "transparency".into()));
        if reported.insert(model.clone()) {
            kept.extend(omitted.map(|what| Note::Omitted {
                model: model.clone(),
                what,
            }));
        }
        placed.push(Model {
            node: *node,
            local: mesh.local,
            asset: mesh.asset.clone(),
            glb: mesh.glb.clone(),
        });
    }
    *notes = kept;
    placed
}

/// A model's mesh, what takes it into its geometry's frame, and what of the
/// file it leaves out.
fn decode(file: &luma_gdtf::Model, key: &str, budget: &mut Budget) -> Result<Decoded, String> {
    let import::Import { glb, omitted } =
        import::from_slice_within(&file.glb, budget).map_err(|why| format!("{why:#}"))?;
    let (lo, hi) = glb.bounds();
    // glTF is Y-up: GDTF's (x, y, z) is its (x, -z, y).
    let extent = (hi - lo).xzy();
    let scale = Vec3::from_array(std::array::from_fn(|i| {
        if file.size[i] > 1e-6 && extent[i] > 1e-6 {
            file.size[i] / extent[i]
        } else {
            1.0
        }
    }));
    let far = lo.abs().max(hi.abs()).xzy() * scale;
    if far.max_element() > MAX_REACH {
        return Err("it reaches too far from its geometry".into());
    }
    let upright = Mat4::from_cols(Vec4::X, Vec4::Z, Vec4::NEG_Y, Vec4::W);
    let parts = glb.nodes.iter().flat_map(|n| &n.primitives);
    let (draws, indices) = parts.fold((0, 0), |(count, total), &p| {
        (count + 1, total + glb.primitives[p].indices.len())
    });
    Ok(Decoded {
        asset: format!("gdtf:{key}#model:{}", file.name).into(),
        glb: Arc::new(glb),
        local: Mat4::from_scale(scale) * upright,
        omitted,
        draws,
        indices,
    })
}

#[cfg(test)]
pub(crate) mod tests;
