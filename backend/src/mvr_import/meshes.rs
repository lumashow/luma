//! The models a planned scene draws: each `.glb` or `.3ds` its geometry and
//! symbols name, once, and where each copy of it stands.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap, HashSet};

use glam::{DAffine3, DMat3, DVec3};
use luma_mvr::{Mvr, Source};
use luma_scene::mesh::import::{import_within, Budget};
use luma_scene::mesh::{three_ds, Glb};

use super::{affine, Plan};

/// Geometry and symbols visited in one scene, which also bounds the instances.
/// A few symbols that place each other twice would otherwise never end.
const MAX_PLACEMENTS: usize = 100_000;
/// Symbols inside symbols, which a symbol that places itself runs into.
const MAX_SYMBOL_DEPTH: usize = 64;
/// Uncompressed, for the models and pictures together.
const MAX_BYTES: u64 = 512 << 20;

/// The object's space from a decoded model's. Both formats load Y-up and in
/// metres, where MVR's `(x, y, z)` is `(x, z, -y) / 1000`.
const MVR_FROM_MODEL: DMat3 = DMat3::from_cols(
    DVec3::new(1000.0, 0.0, 0.0),
    DVec3::new(0.0, 0.0, 1000.0),
    DVec3::new(0.0, -1000.0, 0.0),
);

pub struct Meshes {
    /// Each model the scene draws, once, as the archive has it.
    pub files: Vec<File>,
    /// In [`Plan::nodes`] order.
    pub instances: Vec<Instance>,
    /// The archive's PNG and JPEG entries, which a model's textures may name.
    pub textures: HashMap<String, Vec<u8>>,
    /// The entry names and symbol UUIDs that are drawn but not in the file.
    pub missing: BTreeSet<String>,
}

pub struct File {
    pub name: String,
    pub data: Vec<u8>,
}

/// One copy of a model.
pub struct Instance {
    /// Index into [`Plan::nodes`].
    pub node: usize,
    /// Index into [`Meshes::files`].
    pub file: usize,
    /// From the decoded model's space to the node's frame. Like
    /// [`super::Node::from_mvr`] it may scale, shear or mirror.
    pub transform: DAffine3,
}

/// What the scene places, by index into [`Plan::nodes`], before any of it is
/// unpacked.
struct Placements<'a> {
    /// Archive entries, which the file may lack.
    entries: Vec<(usize, Cow<'a, str>, DAffine3)>,
    /// Symbol UUIDs the file does not define.
    undefined: Vec<(usize, &'a str)>,
}

fn placements<'a>(mvr: &'a Mvr, plan: &Plan<'a>) -> Result<Placements<'a>, String> {
    let symbols: HashMap<_, _> = mvr
        .symdefs()
        .iter()
        .map(|s| (s.uuid.to_ascii_lowercase(), &s.geometry))
        .collect();
    let mut left = MAX_PLACEMENTS;
    let mut spend = |count| {
        left = left
            .checked_sub(count)
            .ok_or("the scene places too much geometry")?;
        Ok::<_, String>(())
    };
    let mut entries = Vec::new();
    let mut undefined = Vec::new();

    for (node, planned) in plan.nodes.iter().enumerate() {
        let geometry = &planned.object.geometry;
        spend(geometry.len())?;
        // Reversed, so that they come off the stack in the file's order.
        let mut pending: Vec<_> = geometry
            .iter()
            .rev()
            .map(|g| (g, planned.from_mvr, 0))
            .collect();
        while let Some((geometry, outer, depth)) = pending.pop() {
            let placed = outer * affine(&geometry.matrix);
            match &geometry.source {
                Source::File(name) => {
                    let transform = placed * DAffine3::from_mat3(MVR_FROM_MODEL);
                    if !transform.as_affine3a().is_finite() {
                        return Err(format!("{name}: placed out of reach"));
                    }
                    entries.push((node, entry(name), transform));
                }
                Source::Symbol(uuid) => {
                    if depth == MAX_SYMBOL_DEPTH {
                        return Err("symbols are nested too deeply".into());
                    }
                    let Some(inner) = symbols.get(&uuid.to_ascii_lowercase()) else {
                        undefined.push((node, uuid.as_str()));
                        continue;
                    };
                    spend(inner.len())?;
                    pending.extend(inner.iter().rev().map(|g| (g, placed, depth + 1)));
                }
            }
        }
    }
    Ok(Placements { entries, undefined })
}

/// What the nodes `of` picks draw that is not in the file, as
/// [`Meshes::missing`] has it. Nothing is unpacked.
///
/// # Errors
/// The scene places too much geometry, or nests symbols too deeply or out of
/// reach.
pub fn missing(
    mvr: &Mvr,
    plan: &Plan,
    of: impl Fn(usize) -> bool,
) -> Result<BTreeSet<String>, String> {
    let placed = placements(mvr, plan)?;
    let held: HashSet<String> = HashSet::from_iter(mvr.file_names().map_err(|e| e.to_string())?);
    let entries = placed
        .entries
        .iter()
        .map(|(node, name, _)| (*node, &**name));
    Ok(entries
        .filter(|(_, name)| !held.contains(*name))
        .chain(placed.undefined)
        .filter(|(node, _)| of(*node))
        .map(|(_, name)| name.to_owned())
        .collect())
}

/// `mvr` is the file `plan` was made from.
///
/// # Errors
/// As [`missing`], or the models and pictures cannot be read or are too large.
pub fn meshes(mvr: &Mvr, plan: &Plan) -> Result<Meshes, String> {
    let placed = placements(mvr, plan)?;
    let drawn = placed.entries;
    let undefined = placed.undefined.into_iter();
    let mut missing: BTreeSet<String> = undefined.map(|(_, uuid)| uuid.to_owned()).collect();

    let wanted: HashSet<&str> = drawn.iter().map(|(_, name, _)| name.as_ref()).collect();
    let textures = wanted.iter().any(|n| has_extension(n, &["glb"]));
    let mut data = mvr
        .files(
            |name| wanted.contains(name) || (textures && is_picture(name)),
            MAX_BYTES,
        )
        .map_err(|e| e.to_string())?;
    let mut files: Vec<File> = Vec::new();
    let mut index: HashMap<&str, usize> = HashMap::new();
    let mut instances = Vec::new();
    for (node, name, transform) in &drawn {
        let file = match index.get(name.as_ref()) {
            Some(&file) => file,
            None => {
                let Some(data) = data.remove(name.as_ref()) else {
                    missing.insert(name.to_string());
                    continue;
                };
                index.insert(name, files.len());
                files.push(File {
                    name: name.to_string(),
                    data,
                });
                files.len() - 1
            }
        };
        instances.push(Instance {
            node: *node,
            file,
            transform: *transform,
        });
    }
    Ok(Meshes {
        files,
        instances,
        // The models have been taken out.
        textures: data,
        missing,
    })
}

impl Meshes {
    /// Decodes one of [`Self::files`], with [`Self::textures`] to find a
    /// `.glb`'s textures in, and pays for it out of `budget`.
    ///
    /// # Errors
    /// The file cannot be read, or the budget does not stretch to it.
    pub fn decode(&self, file: usize, budget: &mut Budget) -> Result<Glb, String> {
        let File { name, data } = &self.files[file];
        let decoded = if has_extension(name, &["3ds"]) {
            three_ds::from_slice(data).and_then(|glb| {
                budget.store(&glb)?;
                Ok(glb)
            })
        } else {
            let textures = self
                .textures
                .iter()
                .map(|(name, data)| (name.as_str(), data.as_slice()))
                .collect();
            import_within(data, &textures, budget).map(|import| import.glb)
        };
        decoded.map_err(|e| format!("{name}: {e:#}"))
    }
}

/// The archive entry a `fileName` means: one with no model extension is `.3ds`.
fn entry(name: &str) -> Cow<'_, str> {
    if has_extension(name, &["3ds", "glb"]) {
        name.into()
    } else {
        format!("{name}.3ds").into()
    }
}

fn is_picture(name: &str) -> bool {
    !name.contains(['/', '\\']) && has_extension(name, &["png", "jpg", "jpeg"])
}

fn has_extension(name: &str, extensions: &[&str]) -> bool {
    name.rsplit_once('.')
        .is_some_and(|(_, end)| extensions.iter().any(|e| end.eq_ignore_ascii_case(e)))
}
