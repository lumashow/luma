//! The models of a planned scene, each a GLB that stands for itself: what an
//! object draws is one file and how that stands in the object's node.
//!
//! The scene puts an object together out of `.glb` and `.3ds` entries and of
//! symbols, each with a matrix that may scale, shear or mirror, under parents
//! that may as well. A node can only stand and turn, so all of that goes into
//! the model's [`Placement`]. One `.glb` keeps its own bytes however it is
//! placed. Several are put together as one file, in the space of the symbol
//! that holds them, so everything that places the symbol shares it.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap, HashSet};

use glam::{DAffine3, DMat3, DMat4, DVec3, Mat4};
use luma_mvr::{Geometry, Mvr, Source};
use luma_scene::asset::Placement;
use luma_scene::mesh::compose::{compose, outside_pictures};
use luma_scene::mesh::export::glb;
use luma_scene::mesh::import::{self, Siblings};
use luma_scene::mesh::{three_ds, MeshData};

use super::{affine, Plan};

/// Geometry and symbols visited in one scene, which also bounds the copies.
/// A few symbols that place each other twice would otherwise never end.
const MAX_PLACEMENTS: usize = 100_000;
/// Symbols inside symbols, which a symbol that places itself runs into.
const MAX_SYMBOL_DEPTH: usize = 64;
const TOO_DEEP: &str = "symbols are nested too deeply";
/// Uncompressed, for the models and pictures together, and again for the
/// models made of them.
const MAX_BYTES: u64 = 512 << 20;

/// The object's space from a model's. Both formats load Y-up and in metres,
/// where MVR's `(x, y, z)` is `(x, z, -y) / 1000`.
pub(crate) const MVR_FROM_MODEL: DMat3 = DMat3::from_cols(
    DVec3::new(1000.0, 0.0, 0.0),
    DVec3::new(0.0, 0.0, 1000.0),
    DVec3::new(0.0, -1000.0, 0.0),
);

pub struct Models {
    pub files: Vec<File>,
    /// By [`Plan::nodes`] index, the file each node draws and how it stands
    /// there.
    pub of: Vec<Option<(usize, Placement)>>,
    /// What is not drawn as the scene has it: why, and of what.
    pub lost: BTreeSet<(String, String)>,
    /// The archive entries that went into [`Self::files`].
    pub used: HashSet<String>,
}

pub struct File {
    pub name: String,
    pub data: Vec<u8>,
}

/// What the scene places, by index into [`Plan::nodes`], before any of it is
/// unpacked.
struct Placements<'a> {
    /// By node, the space its models are put together in, from a model's to
    /// the node's.
    spaces: Vec<DAffine3>,
    /// Archive entries, which the file may lack, in the space of their node.
    entries: Vec<(usize, Cow<'a, str>, DAffine3)>,
    /// Symbol UUIDs the file does not define.
    undefined: Vec<&'a str>,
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
    let from_model = DAffine3::from_mat3(MVR_FROM_MODEL);
    let to_model = from_model.inverse();
    let mut spaces = vec![DAffine3::IDENTITY; plan.nodes.len()];
    let mut entries = Vec::new();
    let mut undefined = Vec::new();

    for (node, planned) in plan.nodes.iter().enumerate() {
        // A light is drawn from its GDTF.
        if planned.has_definition() {
            continue;
        }
        let mut geometry = &planned.object.geometry;
        spend(geometry.len())?;
        // An object that only places a symbol is drawn as the symbol is.
        let mut space = planned.from_mvr;
        let mut depth = 0;
        while let [Geometry {
            source: Source::Symbol(uuid),
            matrix,
        }] = &geometry[..]
        {
            let Some(inner) = symbols.get(&uuid.to_ascii_lowercase()) else {
                break;
            };
            if depth == MAX_SYMBOL_DEPTH {
                return Err(TOO_DEEP.into());
            }
            spend(inner.len())?;
            space *= affine(matrix);
            geometry = inner;
            depth += 1;
        }
        spaces[node] = space * from_model;
        // Reversed, so that they come off the stack in the file's order.
        let mut pending: Vec<_> = geometry
            .iter()
            .rev()
            .map(|g| (g, DAffine3::IDENTITY, depth))
            .collect();
        while let Some((geometry, outer, depth)) = pending.pop() {
            let placed = outer * affine(&geometry.matrix);
            match &geometry.source {
                Source::File(name) => {
                    let transform = to_model * placed * from_model;
                    if !(spaces[node] * transform).as_affine3a().is_finite() {
                        return Err(format!("{name}: placed out of reach"));
                    }
                    entries.push((node, entry(name), transform));
                }
                Source::Symbol(uuid) => {
                    if depth == MAX_SYMBOL_DEPTH {
                        return Err(TOO_DEEP.into());
                    }
                    let Some(inner) = symbols.get(&uuid.to_ascii_lowercase()) else {
                        undefined.push(uuid.as_str());
                        continue;
                    };
                    spend(inner.len())?;
                    pending.extend(inner.iter().rev().map(|g| (g, placed, depth + 1)));
                }
            }
        }
    }
    Ok(Placements {
        spaces,
        entries,
        undefined,
    })
}

/// `mvr` is the file `plan` was made from.
///
/// # Errors
/// The scene places too much geometry, nests symbols too deeply or out of
/// reach, or its models cannot be unpacked or are too large.
pub fn models(mvr: &Mvr, plan: &Plan) -> Result<Models, String> {
    let Placements {
        mut spaces,
        entries,
        undefined,
    } = placements(mvr, plan)?;
    let mut lost = BTreeSet::new();
    let mut lose = |why: &str, of: &str| {
        lost.insert((why.to_owned(), of.to_owned()));
    };
    let absent = "Not drawn, the file lacks its model";
    undefined.iter().for_each(|uuid| lose(absent, uuid));

    let wanted: HashSet<&str> = entries.iter().map(|(_, name, _)| name.as_ref()).collect();
    let pictures = wanted.iter().any(|n| has_extension(n, &["glb"]));
    let data = mvr
        .files(
            |name| wanted.contains(name) || (pictures && is_picture(name)),
            MAX_BYTES,
        )
        .map_err(|e| e.to_string())?;
    let siblings: Siblings = data
        .iter()
        .filter(|(name, _)| is_picture(name))
        .map(|(name, data)| (name.as_str(), data.as_slice()))
        .collect();

    // Each model once, as a GLB, and whether it stands alone.
    let mut sources: Vec<(String, Cow<[u8]>, bool)> = Vec::new();
    let mut index: HashMap<&str, Option<usize>> = HashMap::new();
    let mut used = HashSet::new();
    let mut names: Vec<_> = wanted.into_iter().collect();
    names.sort_unstable();
    for name in names {
        let Some(data) = data.get(name) else {
            lose(absent, name);
            index.insert(name, None);
            continue;
        };
        let read = read(name, data, &siblings).map_err(|error| {
            lose(
                &format!("Not drawn, its model cannot be read ({error})"),
                name,
            );
        });
        let source = read.ok().map(|read| {
            for what in read.omitted {
                lose(&format!("Drawn without {what}"), name);
            }
            used.insert(name.to_owned());
            sources.push((stem(name), read.glb, read.pictures.is_empty()));
            used.extend(read.pictures);
            sources.len() - 1
        });
        index.insert(name, source);
    }

    let mut copies: Vec<Vec<(usize, DAffine3)>> = vec![Vec::new(); plan.nodes.len()];
    for (node, name, transform) in &entries {
        let Some(source) = index[name.as_ref()] else {
            continue;
        };
        let at = snapped(spaces[*node] * *transform);
        // Scaled to nothing along some axis, it has no side to light.
        if at.is_finite() && at.inverse().is_finite() {
            copies[*node].push((source, *transform));
        } else {
            lose("Not drawn, the scene scales it flat", name);
        }
    }

    let bytes: Vec<&[u8]> = sources.iter().map(|(_, data, _)| data.as_ref()).collect();
    let mut files: Vec<File> = Vec::new();
    let mut made: HashMap<Vec<(usize, [u32; 16])>, Option<usize>> = HashMap::new();
    let mut left = MAX_BYTES;
    let mut of = Vec::with_capacity(plan.nodes.len());
    for ((planned, copies), space) in plan.nodes.iter().zip(&mut copies).zip(&mut spaces) {
        let mut add = |file: File| {
            left = left
                .checked_sub(file.data.len() as u64)
                .ok_or("the scene's models are too large")?;
            files.push(file);
            Ok::<_, String>(files.len() - 1)
        };
        if copies.is_empty() {
            of.push(None);
            continue;
        }
        // One model needs no file to stand in.
        if let [(_, at)] = &mut copies[..] {
            *space *= std::mem::replace(at, DAffine3::IDENTITY);
        }
        let Some(placement) = Placement::new(snapped(*space)) else {
            lose("Not drawn, the scene puts it out of reach", &planned.name());
            of.push(None);
            continue;
        };
        let copies: Vec<_> = copies.iter().map(|(s, at)| (*s, snapped(*at))).collect();
        let key = copies
            .iter()
            .map(|(source, at)| (*source, at.to_cols_array().map(f32::to_bits)))
            .collect();
        if let Some(&file) = made.get(&key) {
            of.push(file.map(|file| (file, placement)));
            continue;
        }
        let (name, data, alone) = &sources[copies[0].0];
        let composed = match copies[..] {
            [_] if *alone => Ok(data.to_vec()),
            _ => whole(&bytes, &siblings, &copies),
        };
        let file = match composed {
            Ok(data) => Some(add(File {
                name: format!("{name}.glb"),
                data,
            })?),
            Err(why) => {
                lose(&format!("Not drawn, {why}"), &planned.name());
                None
            }
        };
        made.insert(key, file);
        of.push(file.map(|file| (file, placement)));
    }
    Ok(Models {
        files,
        of,
        lost,
        used,
    })
}

/// The copies as one GLB that the stage can read.
fn whole(
    sources: &[&[u8]],
    siblings: &Siblings,
    copies: &[(usize, Mat4)],
) -> Result<Vec<u8>, String> {
    compose(sources, siblings, copies)
        .and_then(|data| import::from_slice(&data).map(|_| data))
        .map_err(|e| format!("{e:#}"))
}

struct Read<'a> {
    glb: Cow<'a, [u8]>,
    /// The other files it takes pictures from.
    pictures: Vec<String>,
    /// What the stage does not show of it.
    omitted: Vec<String>,
}

fn read<'a>(name: &str, data: &'a [u8], siblings: &Siblings) -> Result<Read<'a>, String> {
    if has_extension(name, &["3ds"]) {
        let model = three_ds::from_slice(data).map_err(|e| format!("{e:#}"))?;
        // The reader joins a file's meshes into one.
        let [primitive] = &model.primitives[..] else {
            return Err("it is not one mesh".into());
        };
        let mesh = MeshData {
            key: String::new(),
            vertices: primitive.vertices.clone(),
            indices: primitive.indices.clone(),
        };
        return Ok(Read {
            glb: glb(&mesh, &primitive.material).into(),
            pictures: Vec::new(),
            omitted: vec!["the materials of its 3DS file".into()],
        });
    }
    let model = import::from_slice_with_siblings(data, siblings).map_err(|e| format!("{e:#}"))?;
    Ok(Read {
        glb: data.into(),
        pictures: outside_pictures(data).map_err(|e| format!("{e:#}"))?,
        omitted: model.omitted.iter().map(ToString::to_string).collect(),
    })
}

/// `transform` without the digits its file did not mean. A scene writes a
/// turned object's axes to about six of them, which leaves each with its own
/// few millionths of scale and shear. Kept, none would draw its model as it
/// is, and no two symbols put together alike would share a file. This rounds
/// each axis to five digits, and where it starts from to a hundredth of a
/// millimetre.
fn snapped(transform: DAffine3) -> Mat4 {
    let round = |v: DVec3, per_step: f64| {
        // Adding zero makes one zero of the two.
        let round = |v: f64| (v * per_step).round() / per_step + 0.0;
        DVec3::from(v.to_array().map(round))
    };
    let axis = |v: DVec3| match v.abs().max_element() {
        0.0 => v,
        // A hair up, so that 0.999999 is measured like 1.
        size => round(v, 10_f64.powf(5.0 - (size * 1.001).log10().floor())),
    };
    let DMat3 {
        x_axis,
        y_axis,
        z_axis,
    } = transform.matrix3;
    DMat4::from(DAffine3::from_cols(
        axis(x_axis),
        axis(y_axis),
        axis(z_axis),
        round(transform.translation, 1e5),
    ))
    .as_mat4()
}

/// The archive entry a `fileName` means: one with no model extension is `.3ds`.
fn entry(name: &str) -> Cow<'_, str> {
    if has_extension(name, &["3ds", "glb"]) {
        name.into()
    } else {
        format!("{name}.3ds").into()
    }
}

fn stem(name: &str) -> String {
    name.rsplit_once('.')
        .map_or(name, |(stem, _)| stem)
        .to_owned()
}

fn is_picture(name: &str) -> bool {
    !name.contains(['/', '\\']) && has_extension(name, &["png", "jpg", "jpeg"])
}

fn has_extension(name: &str, extensions: &[&str]) -> bool {
    name.rsplit_once('.')
        .is_some_and(|(_, end)| extensions.iter().any(|e| end.eq_ignore_ascii_case(e)))
}
