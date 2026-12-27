//! Reading a GLB that did not ship with the app: a venue model someone
//! exported, possibly synced from another member's machine.
//!
//! Nothing in the file is believed. It opens no other file, every offset and
//! index is checked before it is used, and what it may take up once decoded is
//! bounded however small the file is. What comes out is the same [`Glb`] the
//! shipped meshes load into. What the stage cannot show is either refused or
//! named in [`Import::omitted`], never dropped in silence.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::io::{Cursor, Read};
use std::sync::Arc;

use anyhow::{bail, ensure, Context, Result};
use glam::{Mat3, Mat4, Quat, Vec3};
use gltf::accessor::{DataType, Dimensions};
use gltf::json::validation::Validate;
use gltf::mesh::{Mode, Semantic};
use gltf::texture::WrappingMode;

use super::{read_primitive, reversed, solidify, Glb, Image, Maps, Node, Primitive};

/// The largest file read.
pub const MAX_FILE_BYTES: u64 = 256 * 1024 * 1024;

/// The scene description inside the file, as JSON.
const MAX_JSON_BYTES: usize = 32 * 1024 * 1024;

/// JSON objects in it. A few bytes of JSON become a few hundred in memory, so
/// its size alone does not bound what parsing it takes.
const MAX_JSON_OBJECTS: usize = 1_000_000;

/// A material's name is copied to every primitive made of it.
const MAX_NAME_BYTES: usize = 1024;

/// The side every GPU the app runs on takes a texture of.
const MAX_TEXTURE_SIDE: u32 = 8192;

/// How far from the model's origin a vertex may lie, metres.
const MAX_REACH: f32 = 1e9;

/// A model ready to draw, and what of its file it does not show.
pub struct Import {
    pub glb: Glb,
    /// Ordered, each kind once, for showing to whoever imported the file.
    pub omitted: BTreeSet<Omission>,
}

/// Something in the file the stage does not show as its author made it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Omission {
    /// Scenes besides the one the file opens on.
    OtherScenes,
    /// Primitives of points or lines.
    PointsAndLines,
    /// Meshes scaled to nothing along some axis, which leaves them no side to
    /// light.
    CollapsedMeshes,
    /// Skinned meshes stand in the pose they were modelled in.
    Skinning,
    /// Morph targets: the mesh keeps its base shape.
    MorphTargets,
    Animations,
    Cameras,
    VertexColors,
    /// Cut-out materials are drawn solid.
    CutOuts,
    /// A texture that stops or mirrors at its edge repeats instead.
    TextureWrapping,
    /// Maps laid out on other coordinates than the base colour's, or on none.
    TextureCoordinates,
    /// A glTF extension the file uses and can be read without.
    Extension(String),
}

impl fmt::Display for Omission {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::OtherScenes => "other scenes in the file",
            Self::PointsAndLines => "points and lines",
            Self::CollapsedMeshes => "meshes scaled to zero",
            Self::Skinning => "skeletal poses",
            Self::MorphTargets => "morph targets",
            Self::Animations => "animations",
            Self::Cameras => "cameras",
            Self::VertexColors => "vertex colors",
            Self::CutOuts => "cut-out transparency",
            Self::TextureWrapping => "texture edge modes",
            Self::TextureCoordinates => "textures on a second set of coordinates",
            Self::Extension(name) => return write!(f, "the {name} extension"),
        })
    }
}

/// What a model may still take up. A mesh is stored once and drawn by any
/// number of nodes, so both what is stored and what is drawn are counted: the
/// first is memory, the second every pass over the model.
#[derive(Clone, Copy)]
pub struct Budget {
    nodes: usize,
    /// Primitives, once per node that draws them.
    draws: usize,
    /// Stored vertices. A single buffer of them all stays under the 256 MiB
    /// every GPU takes.
    vertices: usize,
    /// Stored indices.
    indices: usize,
    /// Vertices and indices, once per node that draws them.
    drawn: usize,
    /// Count shared views again each time a distinct image decodes them.
    encoded: usize,
    /// Texture pixels, four bytes each.
    pixels: usize,
}

impl Budget {
    /// The cost of a decode (before minus after), or what remains after
    /// admitting an already decoded model at that same cost.
    pub fn minus(mut self, other: Self) -> Result<Self> {
        spend(&mut self.nodes, other.nodes, "nodes")?;
        spend(&mut self.draws, other.draws, "parts")?;
        spend(&mut self.vertices, other.vertices, "vertices")?;
        spend(&mut self.indices, other.indices, "triangles")?;
        spend(&mut self.drawn, other.drawn, "drawn elements")?;
        spend(&mut self.encoded, other.encoded, "encoded bytes")?;
        spend(&mut self.pixels, other.pixels, "pixels")?;
        Ok(self)
    }

    /// A fixture shares the stage with other models. All its modes together
    /// can use one such budget.
    #[must_use]
    pub fn fixture() -> Self {
        Self {
            nodes: 4096,
            draws: 4096,
            vertices: 250_000,
            indices: 1_000_000,
            drawn: 4_000_000,
            encoded: 64 * 1024 * 1024,
            pixels: 16 * 1024 * 1024,
        }
    }
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            nodes: 100_000,
            draws: 100_000,
            vertices: 4_000_000,
            indices: 12_000_000,
            drawn: 64_000_000,
            encoded: 512 * 1024 * 1024,
            pixels: 128 * 1024 * 1024,
        }
    }
}

fn check_reach(world: Mat4, far: Vec3) -> Result<()> {
    let [x, y, z, origin] = world
        .to_cols_array_2d()
        .map(|c| Vec3::new(c[0], c[1], c[2]));
    let reach = (x * far.x).abs() + (y * far.y).abs() + (z * far.z).abs() + origin.abs();
    ensure!(
        reach.max_element() <= MAX_REACH,
        "a node is placed out of reach"
    );
    Ok(())
}

fn spend(left: &mut usize, amount: usize, what: &str) -> Result<()> {
    *left = left
        .checked_sub(amount)
        .with_context(|| format!("the model has too many {what}"))?;
    Ok(())
}

/// The pictures that came with a model, such as the others in its MVR archive,
/// by file name. A model's textures may name one of these. The map is all that
/// is looked in: a name it lacks is refused like any other outside file.
pub type Siblings<'a> = HashMap<&'a str, &'a [u8]>;

/// Read a model from an open file or stream, off the UI thread.
pub fn read(reader: impl Read, budget: &mut Budget) -> Result<Import> {
    let mut bytes = Vec::new();
    reader.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes)?;
    from_slice_within(&bytes, budget)
}

/// Read a model from the bytes of a `.glb` file, off the UI thread.
pub fn from_slice(bytes: &[u8]) -> Result<Import> {
    from_slice_with_siblings(bytes, &Siblings::new())
}

/// [`from_slice`] for a model whose textures may be among `siblings`. Only its
/// textures: the model's own data is still all in `bytes`.
pub fn from_slice_with_siblings(bytes: &[u8], siblings: &Siblings) -> Result<Import> {
    import_within(bytes, siblings, &mut Budget::default())
}

/// [`from_slice`] for one of several models that are held together, such as a
/// fixture's parts: each takes what it needs from the same `budget`.
pub fn from_slice_within(bytes: &[u8], budget: &mut Budget) -> Result<Import> {
    import_within(bytes, &Siblings::new(), budget)
}

/// [`from_slice_with_siblings`] for one of several models held together.
pub fn import_within(bytes: &[u8], siblings: &Siblings, budget: &mut Budget) -> Result<Import> {
    ensure!(
        bytes.len() as u64 <= MAX_FILE_BYTES,
        "the file is larger than {} MB",
        MAX_FILE_BYTES / (1024 * 1024)
    );
    let (json, bin) = chunks(bytes)?;
    let document = parse(json)?;
    let buffers = buffers(&document, bin)?;
    let mut importer = Importer {
        document: &document,
        siblings,
        buffers,
        budget,
        meshes: HashMap::new(),
        placed: HashMap::new(),
        image_of: HashMap::new(),
        primitives: Vec::new(),
        images: Vec::new(),
        omitted: BTreeSet::new(),
    };
    let nodes = importer.scene()?;
    ensure!(
        nodes.iter().any(|node| !node.primitives.is_empty()),
        "the model has nothing to draw"
    );
    solidify(&mut importer.primitives, &importer.images);
    let glb = Glb {
        nodes,
        primitives: importer.primitives,
        images: importer.images,
        measured: std::sync::OnceLock::new(),
        node_measured: std::sync::OnceLock::new(),
        mirrored: std::sync::OnceLock::new(),
    };
    // Frame assembly asks for both. Measured here, they are never its wait.
    let _ = (glb.bounds(), glb.node_bounds(0));
    Ok(Import {
        glb,
        omitted: importer.omitted,
    })
}

/// The JSON and binary chunks of a GLB.
pub(super) fn chunks(bytes: &[u8]) -> Result<(&[u8], Option<&[u8]>)> {
    ensure!(bytes.starts_with(b"glTF"), "this is not a GLB file");
    let word = |at: usize| {
        let word = bytes.get(at..at + 4).context("the file is cut short")?;
        Ok::<_, anyhow::Error>(u32::from_le_bytes(word.try_into()?))
    };
    let version = word(4)?;
    ensure!(version == 2, "this is glTF {version}; only glTF 2 is read");
    let file = bytes
        .get(..word(8)? as usize)
        .context("the file is cut short")?;
    let chunk = |at: usize| {
        let body = file.get(at + 8..).context("the file is cut short")?;
        let body = body
            .get(..word(at)? as usize)
            .context("the file is cut short")?;
        Ok::<_, anyhow::Error>((&file[at + 4..at + 8], body))
    };
    let (kind, json) = chunk(12)?;
    ensure!(kind == b"JSON", "the file has no scene description");
    let next = (20 + json.len()).next_multiple_of(4);
    // A reader skips a chunk it does not know, and only the second chunk may
    // be the binary one.
    let bin = if next < file.len() {
        let (kind, bin) = chunk(next)?;
        (kind == b"BIN\0").then_some(bin)
    } else {
        None
    };
    Ok((json, bin))
}

pub(super) fn parse(json: &[u8]) -> Result<gltf::Document> {
    ensure!(
        json.len() <= MAX_JSON_BYTES
            && json.iter().filter(|&&byte| byte == b'{').count() <= MAX_JSON_OBJECTS,
        "the scene description is too large"
    );
    let root = gltf::json::Root::from_slice(json).context("the scene description is malformed")?;
    if let Some(name) = root.extensions_required.first() {
        bail!(
            "the model cannot be read without the {} extension",
            shown(name)
        );
    }
    // gltf-json clones these bounds for every primitive sharing a position accessor.
    for accessor in &root.accessors {
        for bound in accessor.min.iter().chain(&accessor.max) {
            ensure!(
                bound.as_array().is_some_and(
                    |values| values.len() <= 16 && values.iter().all(|v| v.is_number())
                ),
                "invalid accessor bounds"
            );
        }
    }
    // The checks below index with these before anything has checked them.
    let positions = gltf::json::validation::Checked::Valid(Semantic::Positions);
    for mesh in &root.meshes {
        for primitive in &mesh.primitives {
            let index = primitive.attributes.get(&positions);
            ensure!(
                index.is_none_or(|index| index.value() < root.accessors.len()),
                "a mesh refers to data the file does not have"
            );
        }
    }
    let mut fault = None;
    root.validate(&root, gltf::json::Path::new, &mut |path, error| {
        fault.get_or_insert_with(|| format!("{}: {error}", shown(path().as_str())));
    });
    if let Some(fault) = fault {
        bail!("the scene description is malformed: {fault}");
    }
    ensure!(
        root.materials
            .iter()
            .filter_map(|material| material.name.as_ref())
            .all(|name| name.len() <= MAX_NAME_BYTES),
        "a material's name is too long"
    );
    Ok(gltf::Document::from_json_without_validation(root))
}

/// The start of a string out of the file, for a message.
fn shown(text: &str) -> String {
    text.chars().take(80).collect()
}

/// Every buffer, cut to the length it declares.
pub(super) fn buffers<'a>(
    document: &gltf::Document,
    bin: Option<&'a [u8]>,
) -> Result<Vec<Cow<'a, [u8]>>> {
    document
        .as_json()
        .buffers
        .iter()
        .enumerate()
        .map(|(index, buffer)| {
            let length = usize::try_from(buffer.byte_length.0)?;
            let mut data = match &buffer.uri {
                Some(uri) => Cow::Owned(data_uri(uri)?),
                None => Cow::Borrowed(
                    bin.filter(|_| index == 0)
                        .context("the model's data is not in the file")?,
                ),
            };
            ensure!(data.len() >= length, "the model's data is cut short");
            match &mut data {
                Cow::Borrowed(data) => *data = &data[..length],
                Cow::Owned(data) => data.truncate(length),
            }
            Ok(data)
        })
        .collect()
}

/// The bytes a `data:` URI spells out. Any other URI names something outside
/// the file, which is never opened.
fn data_uri(uri: &str) -> Result<Vec<u8>> {
    ensure!(
        uri.starts_with("data:"),
        "the model refers to another file, {}; export it with everything embedded",
        shown(uri)
    );
    Ok(gltf::buffer::Data::from_source(gltf::buffer::Source::Uri(uri), None)?.0)
}

/// The sibling a URI names, as it is spelled or with its `%20`s read. Only a
/// bare file name names one; a path or a URL never does, whatever the map
/// holds.
pub(super) fn sibling<'a>(siblings: &Siblings<'a>, uri: &str) -> Option<&'a [u8]> {
    let find = |name: &str| {
        let bare = !name.contains(['/', '\\', ':']) && !matches!(name, "" | "." | "..");
        siblings.get(name).copied().filter(|_| bare)
    };
    find(uri).or_else(|| find(&urlencoding::decode(uri).ok()?))
}

/// The bytes of a buffer view, if its buffer has them all.
fn span<'b>(buffers: &'b [Cow<[u8]>], view: &gltf::buffer::View) -> Option<&'b [u8]> {
    let end = view.offset().checked_add(view.length())?;
    buffers[view.buffer().index()].get(view.offset()..end)
}

struct Importer<'a> {
    document: &'a gltf::Document,
    siblings: &'a Siblings<'a>,
    buffers: Vec<Cow<'a, [u8]>>,
    budget: &'a mut Budget,
    /// Decoded meshes by glTF index, as they are wound in the file.
    meshes: HashMap<usize, Vec<Primitive>>,
    /// Where a mesh's primitives are in `primitives`, by glTF index and
    /// whether they are the mirrored ones.
    placed: HashMap<(usize, bool), Vec<usize>>,
    /// Where a glTF image is in `images`.
    image_of: HashMap<usize, usize>,
    primitives: Vec<Primitive>,
    images: Vec<Image>,
    omitted: BTreeSet<Omission>,
}

impl<'a> Importer<'a> {
    /// The scene the file opens on, or its first when it names none, parents
    /// before children.
    fn scene(&mut self) -> Result<Vec<Node>> {
        let document = self.document;
        let scene = document
            .default_scene()
            .or_else(|| document.scenes().next())
            .context("the file has no scene")?;
        let mut omit = |when: bool, what| {
            if when {
                self.omitted.insert(what);
            }
        };
        omit(document.scenes().len() > 1, Omission::OtherScenes);
        omit(document.animations().len() > 0, Omission::Animations);
        for name in document.extensions_used() {
            omit(
                name != "KHR_materials_transmission",
                Omission::Extension(shown(name)),
            );
        }

        let mut nodes = Vec::new();
        let mut worlds: Vec<Mat4> = Vec::new();
        // A stack of the file's depth would be the file's to overflow. Each
        // node is reached once, which is what makes the graph a tree.
        let mut reached = vec![false; document.nodes().len()];
        let mut reach = |node: &gltf::Node| {
            ensure!(
                !std::mem::replace(&mut reached[node.index()], true),
                "node {} has more than one parent",
                node.index()
            );
            Ok(())
        };
        let mut pending = Vec::new();
        for root in scene.nodes() {
            reach(&root)?;
            pending.push((root, None));
        }
        pending.reverse();
        while let Some((node, parent)) = pending.pop() {
            spend(&mut self.budget.nodes, 1, "nodes")?;
            let index = nodes.len();
            let local = local_matrix(&node)
                .with_context(|| format!("node {} has an unusable transform", node.index()))?;
            let world = parent.map_or(Mat4::IDENTITY, |parent: usize| worlds[parent]) * local;
            ensure!(world.is_finite(), "a node is placed out of reach");
            let siblings = pending.len();
            for child in node.children() {
                reach(&child)?;
                pending.push((child, Some(index)));
            }
            pending[siblings..].reverse();
            if node.camera().is_some() {
                self.omitted.insert(Omission::Cameras);
            }
            if node.skin().is_some() {
                self.omitted.insert(Omission::Skinning);
            }
            let primitives = match node.mesh() {
                Some(mesh) => self.place(&mesh, world)?,
                None => Vec::new(),
            };
            worlds.push(world);
            nodes.push(Node {
                name: node.name().map(str::to_owned),
                parent,
                local,
                primitives,
            });
        }
        Ok(nodes)
    }

    /// The primitives a node at `world` draws for `mesh`.
    fn place(&mut self, mesh: &gltf::Mesh<'a>, world: Mat4) -> Result<Vec<usize>> {
        // Normals go through the inverse, which a collapsed node has none of:
        // it comes out infinite or NaN.
        let inverse = Mat3::from_mat4(world).inverse().to_cols_array();
        if !inverse.iter().all(|c| c.abs() < 1e12) {
            self.omitted.insert(Omission::CollapsedMeshes);
            return Ok(Vec::new());
        }
        spend(
            &mut self.budget.draws,
            mesh.primitives().len(),
            "separate parts",
        )?;
        if !self.meshes.contains_key(&mesh.index()) {
            let decoded = mesh
                .primitives()
                .filter_map(|primitive| {
                    self.primitive(&primitive)
                        .with_context(|| format!("mesh {}", mesh.index()))
                        .transpose()
                })
                .collect::<Result<_>>()?;
            self.meshes.insert(mesh.index(), decoded);
        }
        let decoded = &self.meshes[&mesh.index()];
        for primitive in decoded {
            spend(
                &mut self.budget.drawn,
                primitive.vertices.len() + primitive.indices.len(),
                "triangles",
            )?;
            let far = primitive
                .vertices
                .iter()
                .fold(Vec3::ZERO, |far, v| far.max(Vec3::from(v.position).abs()));
            check_reach(world, far)?;
        }
        // The shader tells a face's front by its winding, and a mirrored node
        // turns that around, so it draws a copy wound the other way. The two
        // share their vertices.
        let mirrored = world.determinant() < 0.0;
        let key = (mesh.index(), mirrored);
        if !self.placed.contains_key(&key) {
            let mut at = Vec::with_capacity(decoded.len());
            for primitive in decoded {
                let mut primitive = primitive.clone();
                if mirrored {
                    spend(
                        &mut self.budget.indices,
                        primitive.indices.len(),
                        "triangles",
                    )?;
                    primitive.indices = reversed(&primitive.indices);
                }
                at.push(self.primitives.len());
                self.primitives.push(primitive);
            }
            self.placed.insert(key, at);
        }
        Ok(self.placed[&key].clone())
    }

    /// Decode a primitive, or `None` when it has no triangles.
    fn primitive(&mut self, primitive: &gltf::Primitive<'a>) -> Result<Option<Primitive>> {
        if !self.check(primitive)? {
            return Ok(None);
        }
        let Some(mut decoded) = read_primitive(primitive, &self.buffers) else {
            return Ok(None);
        };
        let material = &mut decoded.material;
        ensure!(
            material.base_color.is_finite()
                && material.emissive.is_finite()
                && material.metallic.is_finite()
                && material.roughness.is_finite()
                && material.normal_scale.is_finite()
                && material.occlusion_strength.is_finite(),
            "a material has an unusable value"
        );
        material.base_color = material.base_color.clamp(Vec3::ZERO, Vec3::ONE);
        material.emissive = material.emissive.clamp(Vec3::ZERO, Vec3::ONE);
        material.metallic = material.metallic.clamp(0.0, 1.0);
        material.roughness = material.roughness.clamp(0.0, 1.0);
        material.occlusion_strength = material.occlusion_strength.clamp(0.0, 1.0);
        for image in [
            &mut decoded.base_color_image,
            &mut decoded.normal_image,
            &mut decoded.metallic_roughness_image,
            &mut decoded.occlusion_image,
            &mut decoded.emissive_image,
        ]
        .into_iter()
        .flatten()
        {
            *image = self
                .image(*image)
                .with_context(|| format!("texture image {image}"))?;
        }
        Ok(Some(decoded))
    }

    /// Check everything [`read_primitive`] takes for granted, pay for what it
    /// will allocate, and note what it leaves out. False when the primitive
    /// has no triangles to read.
    fn check(&mut self, primitive: &gltf::Primitive<'a>) -> Result<bool> {
        let strip = match primitive.mode() {
            Mode::Triangles => false,
            Mode::TriangleStrip | Mode::TriangleFan => true,
            Mode::Points | Mode::Lines | Mode::LineLoop | Mode::LineStrip => {
                self.omitted.insert(Omission::PointsAndLines);
                return Ok(false);
            }
        };
        let material = primitive.material();
        let maps = Maps::of(&material);
        let uv_set = maps.uv_set();

        let floats = &[DataType::F32][..];
        let positions = primitive
            .get(&Semantic::Positions)
            .context("a mesh has no positions")?;
        self.check_accessor(&positions, Dimensions::Vec3, floats)?;
        let count = positions.count();
        for (semantic, dimensions, types) in [
            (Semantic::Normals, Dimensions::Vec3, floats),
            (Semantic::Tangents, Dimensions::Vec4, floats),
            (
                Semantic::TexCoords(uv_set),
                Dimensions::Vec2,
                &[DataType::F32, DataType::U8, DataType::U16],
            ),
        ] {
            if let Some(accessor) = primitive.get(&semantic) {
                self.check_accessor(&accessor, dimensions, types)?;
                ensure!(
                    accessor.count() == count,
                    "a mesh's attributes differ in length"
                );
            }
        }
        let corners = match primitive.indices() {
            Some(indices) => {
                let types = &[DataType::U8, DataType::U16, DataType::U32];
                self.check_accessor(&indices, Dimensions::Scalar, types)?;
                indices.count()
            }
            None => count,
        };
        let corners = corners.saturating_mul(if strip { 3 } else { 1 });
        spend(&mut self.budget.indices, corners, "triangles")?;
        // Without normals of its own a mesh may be split at every corner.
        let creased = primitive.get(&Semantic::Normals).is_none();
        let vertices = if creased { count.max(corners) } else { count };
        spend(&mut self.budget.vertices, vertices, "vertices")?;

        let reader = primitive.reader(|buffer| Some(&*self.buffers[buffer.index()]));
        ensure!(
            reader
                .read_positions()
                .into_iter()
                .flatten()
                .all(|position| Vec3::from(position).is_finite()),
            "a vertex is nowhere"
        );
        ensure!(
            reader
                .read_indices()
                .into_iter()
                .flat_map(|indices| indices.into_u32())
                .all(|index| (index as usize) < count),
            "a triangle refers to a vertex the mesh does not have"
        );
        let mut tiled = false;
        for [u, v] in reader
            .read_tex_coords(uv_set)
            .into_iter()
            .flat_map(|uvs| uvs.into_f32())
        {
            ensure!(
                u.is_finite() && v.is_finite(),
                "a texture coordinate is nowhere"
            );
            let inside = -1e-3..=1.0 + 1e-3;
            tiled |= !inside.contains(&u) || !inside.contains(&v);
        }

        let has_uvs = primitive.get(&Semantic::TexCoords(uv_set)).is_some();
        let wraps = |(_, texture): &(u32, gltf::Texture)| {
            let sampler = texture.sampler();
            [sampler.wrap_s(), sampler.wrap_t()] != [WrappingMode::Repeat; 2]
        };
        for (present, omission) in [
            (
                primitive.get(&Semantic::Colors(0)).is_some(),
                Omission::VertexColors,
            ),
            (primitive.morph_targets().len() > 0, Omission::MorphTargets),
            (
                material.alpha_mode() == gltf::material::AlphaMode::Mask,
                Omission::CutOuts,
            ),
            (
                maps.iter().any(|&(set, _)| set != uv_set || !has_uvs),
                Omission::TextureCoordinates,
            ),
            (tiled && maps.iter().any(wraps), Omission::TextureWrapping),
        ] {
            if present {
                self.omitted.insert(omission);
            }
        }
        Ok(true)
    }

    /// Check that an accessor is of the expected type and lies in its buffer.
    fn check_accessor(
        &self,
        accessor: &gltf::Accessor,
        dimensions: Dimensions,
        types: &[DataType],
    ) -> Result<()> {
        ensure!(
            accessor.dimensions() == dimensions && types.contains(&accessor.data_type()),
            "a mesh's data is of the wrong type"
        );
        ensure!(
            accessor.sparse().is_none(),
            "the mesh is stored as changes to another, which is not read"
        );
        let view = accessor.view().context("a mesh's data is missing")?;
        let stride = view.stride().unwrap_or(accessor.size());
        let end = accessor
            .count()
            .checked_sub(1)
            .and_then(|last| last.checked_mul(stride))
            .and_then(|last| last.checked_add(accessor.offset()))
            .and_then(|last| last.checked_add(accessor.size()));
        ensure!(
            stride >= accessor.size()
                && end.is_some_and(|end| end <= view.length())
                && span(&self.buffers, &view).is_some(),
            "a mesh's data lies outside the file"
        );
        Ok(())
    }

    /// Decode a glTF image, once however many materials use it, and say where
    /// it is in `images`.
    fn image(&mut self, index: usize) -> Result<usize> {
        if let Some(&at) = self.image_of.get(&index) {
            return Ok(at);
        }
        let source = &self.document.as_json().images[index];
        let encoded = match (&source.buffer_view, &source.uri) {
            (Some(view), _) => {
                let view = self.document.views().nth(view.value());
                Cow::Borrowed(
                    view.and_then(|view| span(&self.buffers, &view))
                        .context("its data lies outside the file")?,
                )
            }
            (None, Some(uri)) => match sibling(self.siblings, uri) {
                Some(bytes) => Cow::Borrowed(bytes),
                None => Cow::Owned(data_uri(uri)?),
            },
            (None, None) => bail!("it has no data"),
        };
        spend(
            &mut self.budget.encoded,
            encoded.len(),
            "encoded texture data",
        )?;
        // The bytes say what they are more reliably than the declared type.
        let format = image::guess_format(&encoded)
            .ok()
            .filter(|f| matches!(f, image::ImageFormat::Png | image::ImageFormat::Jpeg))
            .context("only PNG and JPEG are read")?;
        let mut reader = image::ImageReader::with_format(Cursor::new(&*encoded), format);
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(MAX_TEXTURE_SIDE);
        limits.max_image_height = Some(MAX_TEXTURE_SIDE);
        reader.limits(limits);
        let decoder = reader.into_decoder()?;
        let (width, height) = image::ImageDecoder::dimensions(&decoder);
        ensure!(width > 0 && height > 0, "it is empty");
        spend(
            &mut self.budget.pixels,
            width as usize * height as usize,
            "texture pixels",
        )?;
        let rgba = image::DynamicImage::from_decoder(decoder)?.into_rgba8();
        let at = self.images.len();
        self.images.push(Image {
            width,
            height,
            rgba: Arc::from(rgba.into_raw()),
        });
        self.image_of.insert(index, at);
        Ok(at)
    }
}

/// A node's transform, which may mirror and stretch but not project.
fn local_matrix(node: &gltf::Node) -> Result<Mat4> {
    let mut local = match node.transform() {
        gltf::scene::Transform::Matrix { matrix } => Mat4::from_cols_array_2d(&matrix),
        gltf::scene::Transform::Decomposed {
            translation,
            rotation,
            scale,
        } => Mat4::from_scale_rotation_translation(
            scale.into(),
            Quat::from_array(rotation).normalize(),
            translation.into(),
        ),
    };
    ensure!(local.is_finite(), "it is not a number");
    ensure!(
        local.row(3).abs_diff_eq(glam::Vec4::W, 1e-4),
        "it is a projection"
    );
    // Small projection errors can reverse the determinant at large offsets.
    local.x_axis.w = 0.0;
    local.y_axis.w = 0.0;
    local.z_axis.w = 0.0;
    local.w_axis.w = 1.0;
    Ok(local)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use serde_json::{json, Value};

    /// A GLB under construction. Each `add` returns the index of what it added.
    pub(in crate::mesh) struct Model {
        pub json: Value,
        bin: Vec<u8>,
    }

    impl Model {
        /// A scene drawing `nodes`, with no meshes yet.
        fn new(nodes: Value) -> Self {
            let roots: Vec<usize> = (0..nodes.as_array().unwrap().len()).collect();
            let json = json!({
                "asset": { "version": "2.0" },
                "scene": 0,
                "scenes": [{ "nodes": roots }],
                "nodes": nodes,
                "buffers": [{ "byteLength": 0 }],
            });
            let bin = Vec::new();
            Self { json, bin }
        }

        /// One node drawing the unit triangle in XY, facing +Z.
        pub fn triangle() -> Self {
            let mut model = Self::new(json!([{ "mesh": 0 }]));
            let attributes = model.unit_triangle();
            model.add(
                "meshes",
                json!({ "primitives": [{ "attributes": attributes }] }),
            );
            model
        }

        fn unit_triangle(&mut self) -> Value {
            let position = self.floats(&[[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]]);
            let normal = self.floats(&[[0.0, 0.0, 1.0]; 3]);
            let uv = self.floats(&[[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]]);
            json!({ "POSITION": position, "NORMAL": normal, "TEXCOORD_0": uv })
        }

        fn add(&mut self, list: &str, value: Value) -> usize {
            let list = &mut self.json[list];
            if list.is_null() {
                *list = json!([]);
            }
            let list = list.as_array_mut().unwrap();
            list.push(value);
            list.len() - 1
        }

        fn view(&mut self, bytes: &[u8]) -> usize {
            let offset = self.bin.len();
            self.bin.extend(bytes);
            self.bin.resize(self.bin.len().next_multiple_of(4), 0);
            let view = json!({ "buffer": 0, "byteOffset": offset, "byteLength": bytes.len() });
            self.add("bufferViews", view)
        }

        fn floats<const N: usize>(&mut self, rows: &[[f32; N]]) -> usize {
            let view = self.view(bytemuck::cast_slice(rows.as_flattened()));
            let bound = |pick: fn(f32, f32) -> f32| -> Vec<f32> {
                (0..N)
                    .map(|axis| rows.iter().map(|row| row[axis]).reduce(pick).unwrap())
                    .collect()
            };
            let (min, max) = (bound(f32::min), bound(f32::max));
            self.add(
                "accessors",
                json!({
                    "bufferView": view, "componentType": 5126, "type": format!("VEC{N}"),
                    "count": rows.len(), "min": min, "max": max,
                }),
            )
        }

        fn indices(&mut self, indices: &[u16]) -> usize {
            let view = self.view(bytemuck::cast_slice(indices));
            self.add(
                "accessors",
                json!({
                    "bufferView": view, "componentType": 5123, "type": "SCALAR",
                    "count": indices.len(),
                }),
            )
        }

        pub fn glb(&self) -> Vec<u8> {
            let mut json = self.json.clone();
            if json["buffers"][0]["byteLength"] == json!(0) {
                json["buffers"][0]["byteLength"] = json!(self.bin.len());
            }
            let mut text = serde_json::to_vec(&json).unwrap();
            text.resize(text.len().next_multiple_of(4), b' ');
            let mut glb = b"glTF".to_vec();
            let words = |glb: &mut Vec<u8>, word: usize| glb.extend((word as u32).to_le_bytes());
            words(&mut glb, 2);
            words(&mut glb, 12 + 8 + text.len() + 8 + self.bin.len());
            words(&mut glb, text.len());
            glb.extend(b"JSON");
            glb.extend(&text);
            words(&mut glb, self.bin.len());
            glb.extend(b"BIN\0");
            glb.extend(&self.bin);
            glb
        }

        fn import(&self) -> Import {
            from_slice(&self.glb()).unwrap()
        }

        fn refusal(&self) -> String {
            match from_slice(&self.glb()) {
                Ok(_) => panic!("the model was read: {}", self.json),
                Err(error) => format!("{error:#}"),
            }
        }
    }

    fn png(image: impl Into<image::DynamicImage>) -> Vec<u8> {
        let mut png = Cursor::new(Vec::new());
        let image: image::DynamicImage = image.into();
        image.write_to(&mut png, image::ImageFormat::Png).unwrap();
        png.into_inner()
    }

    fn worlds(glb: &Glb) -> Vec<Mat4> {
        glb.world_matrices(Mat4::IDENTITY, &HashMap::new())
    }

    /// Every drawn triangle's corners in model space, with the normal the
    /// renderer gives the first.
    fn faces(glb: &Glb) -> Vec<([Vec3; 3], Vec3)> {
        let mut faces = Vec::new();
        for (node, world) in glb.nodes.iter().zip(worlds(glb)) {
            for &p in &node.primitives {
                let primitive = &glb.primitives[p];
                for t in primitive.indices.chunks_exact(3) {
                    let at = |i: usize| &primitive.vertices[t[i] as usize];
                    let corner = |i| world.transform_point3(Vec3::from(at(i).position));
                    let normal = world.inverse().transpose();
                    faces.push((
                        [corner(0), corner(1), corner(2)],
                        normal
                            .transform_vector3(Vec3::from(at(0).normal))
                            .normalize(),
                    ));
                }
            }
        }
        faces
    }

    fn facing([a, b, c]: [Vec3; 3]) -> Vec3 {
        (b - a).cross(c - a).normalize()
    }

    fn close(a: Vec3, b: Vec3) -> bool {
        a.abs_diff_eq(b, 1e-5)
    }

    #[test]
    fn the_scene_the_file_opens_on_is_the_one_drawn() {
        let mut model = Model::triangle();
        model.json["nodes"] = json!([
            { "name": "first", "mesh": 0 },
            { "name": "second", "mesh": 0 },
        ]);
        model.json["scenes"] = json!([{ "nodes": [0] }, { "nodes": [1] }]);
        for (scene, name) in [
            (json!(1), "second"),
            (json!(0), "first"),
            (Value::Null, "first"),
        ] {
            model.json["scene"] = scene;
            let import = model.import();
            let names: Vec<_> = import.glb.nodes.iter().map(|n| n.name.as_deref()).collect();
            assert_eq!(names, [Some(name)]);
            assert!(import.omitted.contains(&Omission::OtherScenes));
        }
    }

    #[test]
    fn nested_transforms_compose_and_keep_their_hierarchy() {
        let mut model = Model::triangle();
        let turn = std::f32::consts::FRAC_1_SQRT_2;
        model.json["scenes"][0]["nodes"] = json!([0]);
        model.json["nodes"] = json!([
            // A quarter turn about Z over an uneven scale.
            { "name": "truss", "translation": [10, 0, 0], "rotation": [0, 0, turn, turn],
              "scale": [2, 3, 4], "children": [2, 1] },
            { "name": "late", "mesh": 0 },
            { "name": "early", "mesh": 0,
              "matrix": [1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 1, 1, 1, 1] },
        ]);
        let Import { glb, omitted } = model.import();
        assert!(omitted.is_empty());
        let tree: Vec<_> = glb
            .nodes
            .iter()
            .map(|node| (node.name.as_deref().unwrap(), node.parent))
            .collect();
        assert_eq!(
            tree,
            [("truss", None), ("early", Some(0)), ("late", Some(0))]
        );

        // (1, 1, 1) scales to (2, 3, 4), turns to (-3, 2, 4), then moves.
        let faces = faces(&glb);
        assert!(close(faces[0].0[0], Vec3::new(7.0, 2.0, 4.0)));
        assert!(close(faces[0].0[1], Vec3::new(7.0, 4.0, 4.0)));
        let (lo, hi) = glb.bounds();
        assert!(close(lo, Vec3::new(4.0, 0.0, 0.0)) && close(hi, Vec3::new(10.0, 4.0, 4.0)));
        // Both nodes draw the one stored mesh.
        assert_eq!(glb.nodes[1].primitives, glb.nodes[2].primitives);
        assert_eq!(glb.primitives.len(), 1);
    }

    #[test]
    fn a_mirrored_part_is_wound_to_face_the_way_its_normals_point() {
        let mut model = Model::triangle();
        model.json["scenes"][0]["nodes"] = json!([0, 1, 2]);
        model.json["nodes"] = json!([
            { "mesh": 0 },
            { "mesh": 0, "scale": [-1, 2, 1] },
            // Two mirrors make a turn.
            { "scale": [1, 1, -1], "children": [3] },
            { "mesh": 0, "scale": [-1, 1, 1] },
        ]);
        let glb = model.import().glb;
        let faces = faces(&glb);
        assert_eq!(faces.len(), 3);
        for (corners, normal) in faces {
            assert!(close(facing(corners), normal));
        }
        assert_eq!(glb.nodes[0].primitives, glb.nodes[3].primitives);
        let [plain, mirrored] = [0, 1].map(|n| &glb.primitives[glb.nodes[n].primitives[0]]);
        assert!(Arc::ptr_eq(&plain.vertices, &mirrored.vertices));
    }

    #[test]
    fn rounding_in_a_translation_does_not_mirror_a_mesh() {
        let mut model = Model::triangle();
        let mut transform = Mat4::from_translation(Vec3::X * 30_000.0);
        transform.x_axis.w = 0.00005;
        model.json["nodes"][0]["matrix"] = json!(transform.to_cols_array());
        let glb = model.import().glb;
        let (corners, normal) = faces(&glb)[0];
        assert!(close(facing(corners), normal));
    }

    #[test]
    fn strips_fans_and_bare_vertices_draw_the_same_quad_as_triangles() {
        let quad = [
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [1.0, 1.0, 0.0],
        ];
        let area = |mode: u32, corners: &[u16], indexed: bool| {
            let mut model = Model::new(json!([{ "mesh": 0 }]));
            let mut primitive = json!({ "mode": mode });
            if indexed {
                primitive["attributes"] = json!({ "POSITION": model.floats(&quad) });
                primitive["indices"] = json!(model.indices(corners));
            } else {
                let spelled: Vec<_> = corners.iter().map(|&i| quad[usize::from(i)]).collect();
                primitive["attributes"] = json!({ "POSITION": model.floats(&spelled) });
            }
            model.add("meshes", json!({ "primitives": [primitive] }));
            faces(&model.import().glb)
                .into_iter()
                .map(|([a, b, c], normal)| {
                    assert!(close(facing([a, b, c]), Vec3::Z) && close(normal, Vec3::Z));
                    (b - a).cross(c - a).length() / 2.0
                })
                .sum::<f32>()
        };
        for indexed in [true, false] {
            for (mode, corners) in [
                (4, &[0, 1, 2, 2, 1, 3][..]),
                (5, &[0, 1, 2, 3]),
                (6, &[0, 1, 3, 2]),
                // A corner that completes no triangle is left over.
                (4, &[0, 1, 2, 2, 1, 3, 0]),
            ] {
                assert!((area(mode, corners, indexed) - 1.0).abs() < 1e-6);
            }
        }
    }

    /// Exporters set solid walls to blend. What covers everything hides what
    /// is behind it, whatever the file calls it.
    #[test]
    fn a_blended_material_is_glass_only_where_something_shows_through() {
        let see_through = |alpha: f32, texel: Option<u8>| {
            let mut model = Model::triangle();
            let mut pbr = json!({ "baseColorFactor": [0.5, 0.5, 0.5, alpha] });
            if let Some(texel) = texel {
                let mut picture = image::RgbaImage::from_pixel(2, 2, image::Rgba([9, 9, 9, 255]));
                picture.put_pixel(1, 1, image::Rgba([9, 9, 9, texel]));
                let view = model.view(&png(picture));
                model.add(
                    "images",
                    json!({ "bufferView": view, "mimeType": "image/png" }),
                );
                model.json["textures"] = json!([{ "source": 0 }]);
                pbr["baseColorTexture"] = json!({ "index": 0 });
            }
            model.json["materials"] =
                json!([{ "alphaMode": "BLEND", "pbrMetallicRoughness": pbr }]);
            model.json["meshes"][0]["primitives"][0]["material"] = json!(0);
            model.import().glb.primitives[0].material.glass.is_some()
        };
        assert!(!see_through(1.0, None));
        assert!(!see_through(1.0, Some(255)));
        assert!(see_through(0.4, None));
        assert!(see_through(0.4, Some(255)));
        assert!(see_through(1.0, Some(128)));
    }

    #[test]
    fn materials_and_embedded_textures_come_through() {
        let mut model = Model::triangle();
        let red = png(image::RgbaImage::from_pixel(
            2,
            3,
            image::Rgba([200, 10, 20, 128]),
        ));
        // 16 bits a channel, which the GPU texture has no room for.
        let grey = png(image::ImageBuffer::<image::Luma<u16>, _>::from_pixel(
            1,
            1,
            image::Luma([0x8080]),
        ));
        let [red, grey] = [red, grey].map(|png| model.view(&png));
        let unused = model.view(b"not a picture");
        for view in [unused, red, grey] {
            model.add(
                "images",
                json!({ "bufferView": view, "mimeType": "image/png" }),
            );
        }
        model.json["textures"] = json!([{ "source": 1 }, { "source": 2 }, { "source": 1 }]);
        model.json["materials"] = json!([{
            "name": "curtain",
            "pbrMetallicRoughness": {
                "baseColorFactor": [0.5, 0.25, 1, 1], "metallicFactor": 0.75,
                "roughnessFactor": 0.5, "baseColorTexture": { "index": 0 },
                "metallicRoughnessTexture": { "index": 1 },
            },
            "normalTexture": { "index": 1, "scale": 0.5 },
            "occlusionTexture": { "index": 1, "strength": 0.25 },
            "emissiveTexture": { "index": 2 },
            "emissiveFactor": [0, 1, 0.5],
        }]);
        model.json["meshes"][0]["primitives"][0]["material"] = json!(0);
        let Import { glb, omitted } = model.import();
        assert!(omitted.is_empty());

        let primitive = &glb.primitives[0];
        assert_eq!(primitive.material_name.as_deref(), Some("curtain"));
        let material = primitive.material;
        assert_eq!(material.base_color, Vec3::new(0.5, 0.25, 1.0));
        assert_eq!(material.emissive, Vec3::new(0.0, 1.0, 0.5));
        assert_eq!([material.metallic, material.roughness], [0.75, 0.5]);
        assert_eq!(
            [material.normal_scale, material.occlusion_strength],
            [0.5, 0.25]
        );
        // The picture nothing draws is not among them, and need not decode.
        assert_eq!(glb.images.len(), 2);
        let image = |at: Option<usize>| &glb.images[at.unwrap()];
        let base = image(primitive.base_color_image);
        assert_eq!((base.width, base.height), (2, 3));
        assert_eq!(*base.rgba, [200, 10, 20, 128].repeat(6));
        assert_eq!(primitive.emissive_image, primitive.base_color_image);
        for map in [
            primitive.normal_image,
            primitive.metallic_roughness_image,
            primitive.occlusion_image,
        ] {
            assert_eq!(*image(map).rgba, [0x80, 0x80, 0x80, 255]);
        }
    }

    #[test]
    fn a_data_uri_is_part_of_the_file() {
        let mut model = Model::triangle();
        // The smallest PNG: one pixel, opaque black or close to it.
        let pixel = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";
        model.add(
            "images",
            json!({ "uri": format!("data:image/png;base64,{pixel}") }),
        );
        model.json["textures"] = json!([{ "source": 0 }]);
        model.json["materials"] =
            json!([{ "pbrMetallicRoughness": { "baseColorTexture": { "index": 0 } } }]);
        model.json["meshes"][0]["primitives"][0]["material"] = json!(0);
        let image = &model.import().glb.images[0];
        assert_eq!((image.width, image.height, image.rgba.len()), (1, 1, 4));
    }

    /// A triangle whose one texture is at `uri`.
    fn textured_from(uri: &str) -> Model {
        let mut model = Model::triangle();
        model.json["images"] = json!([{ "uri": uri }]);
        model.json["textures"] = json!([{ "source": 0 }]);
        model.json["materials"] =
            json!([{ "pbrMetallicRoughness": { "baseColorTexture": { "index": 0 } } }]);
        model.json["meshes"][0]["primitives"][0]["material"] = json!(0);
        model
    }

    #[test]
    fn a_texture_is_found_among_the_files_that_came_with_the_model() {
        let picture = |color: [u8; 4]| png(image::RgbaImage::from_pixel(2, 1, image::Rgba(color)));
        let (yellow, percent) = (picture([250, 200, 0, 255]), picture([9, 9, 9, 255]));
        let mut jpeg = Cursor::new(Vec::new());
        image::RgbImage::new(3, 3)
            .write_to(&mut jpeg, image::ImageFormat::Jpeg)
            .unwrap();
        let jpeg = jpeg.into_inner();
        let siblings = Siblings::from([
            ("Yellow Surface.png", &*yellow),
            ("100%25.png", &*percent),
            ("wall.jpg", &*jpeg),
        ]);
        let first = |uri: &str| {
            let import = from_slice_with_siblings(&textured_from(uri).glb(), &siblings).unwrap();
            assert_eq!(import.glb.primitives[0].base_color_image, Some(0));
            let image = &import.glb.images[0];
            (image.width, image.rgba[0])
        };
        // As Vectorworks spells it, and as glTF asks for it.
        assert_eq!(first("Yellow Surface.png"), (2, 250));
        assert_eq!(first("Yellow%20Surface.png"), (2, 250));
        // A name that is there as spelled is not read any further.
        assert_eq!(first("100%25.png"), (2, 9));
        assert_eq!(first("wall.jpg").0, 3);
    }

    #[test]
    fn only_a_bare_name_that_came_along_is_a_sibling() {
        let picture = png(image::RgbaImage::new(64, 64));
        let names = [
            "a.png",
            "../a.png",
            "/a.png",
            "maps/a.png",
            "maps\\a.png",
            "C:a.png",
            "file:a.png",
            "https://example.com/a.png",
            "..",
            "",
        ];
        let siblings: Siblings = names.into_iter().map(|name| (name, &*picture)).collect();
        let refusal = |model: &Model, siblings: &Siblings, mut budget| match import_within(
            &model.glb(),
            siblings,
            &mut budget,
        ) {
            Ok(_) => panic!("the model was read: {}", model.json),
            Err(error) => format!("{error:#}"),
        };
        let encoded = [
            "..%2Fa.png",
            "maps%5Ca.png",
            "file%3Aa.png",
            "%2E%2E",
            "%ff",
        ];
        for uri in names.into_iter().skip(1).chain(encoded).chain(["b.png"]) {
            let refusal = refusal(&textured_from(uri), &siblings, Budget::default());
            assert!(refusal.contains("another file"), "{uri:?}: {refusal}");
        }
        assert!(textured_from("a.png").refusal().contains("another file"));

        // The model's own data does not come from a sibling.
        let mut model = Model::triangle();
        let bin = model.bin.clone();
        model.json["buffers"][0] = json!({ "uri": "a.bin", "byteLength": bin.len() });
        let refused = refusal(
            &model,
            &Siblings::from([("a.bin", &*bin)]),
            Budget::default(),
        );
        assert!(refused.contains("another file"));

        // A sibling is held to the same limits as a texture inside the file.
        let model = textured_from("a.png");
        let pixels = |pixels| Budget {
            pixels,
            ..Budget::default()
        };
        assert!(import_within(&model.glb(), &siblings, &mut pixels(64 * 64)).is_ok());
        assert!(refusal(&model, &siblings, pixels(64 * 64 - 1)).contains("pixels"));
        let text = Siblings::from([("a.png", &b"not a picture"[..])]);
        assert!(refusal(&model, &text, Budget::default()).contains("PNG and JPEG"));
    }

    #[test]
    fn the_base_colors_coordinates_are_the_ones_kept() {
        let mut model = Model::triangle();
        let second = model.floats(&[[0.5, 0.5], [0.75, 0.5], [0.5, 0.75]]);
        let view = model.view(&png(image::RgbaImage::new(1, 1)));
        model.add(
            "images",
            json!({ "bufferView": view, "mimeType": "image/png" }),
        );
        model.json["textures"] = json!([{ "source": 0 }]);
        model.json["materials"] = json!([{
            "pbrMetallicRoughness": { "baseColorTexture": { "index": 0, "texCoord": 1 } },
            "occlusionTexture": { "index": 0, "texCoord": 0 },
        }]);
        let primitive = &mut model.json["meshes"][0]["primitives"][0];
        primitive["material"] = json!(0);
        primitive["attributes"]["TEXCOORD_1"] = json!(second);
        let Import { glb, omitted } = model.import();
        assert_eq!(glb.primitives[0].vertices[1].uv, [0.75, 0.5]);
        assert!(glb.primitives[0].base_color_image.is_some());
        assert!(glb.primitives[0].occlusion_image.is_none());
        assert_eq!(omitted, BTreeSet::from([Omission::TextureCoordinates]));
    }

    #[test]
    fn what_is_not_shown_is_named() {
        let mut model = Model::triangle();
        let attributes = model.json["meshes"][0]["primitives"][0]["attributes"].clone();
        let colors = model.floats(&[[1.0, 0.0, 0.0]; 3]);
        let mut colored = attributes.clone();
        colored["COLOR_0"] = json!(colors);
        // Application data has no meaning to miss.
        colored["_CAD_LAYER"] = json!(colors);
        model.json["meshes"][0]["primitives"] = json!([
            { "attributes": colored, "material": 0, "targets": [{ "POSITION": 0 }] },
            { "attributes": attributes, "mode": 1 },
        ]);
        model.json["materials"] = json!([{ "alphaMode": "MASK" }]);
        model.json["cameras"] =
            json!([{ "type": "perspective", "perspective": { "yfov": 1, "znear": 1 } }]);
        model.json["skins"] = json!([{ "joints": [0] }]);
        model.json["extensionsUsed"] = json!(["KHR_lights_punctual"]);
        model.json["scenes"][0]["nodes"] = json!([0, 1]);
        model.json["nodes"] = json!([
            { "mesh": 0, "camera": 0, "skin": 0 },
            { "mesh": 0, "scale": [1, 0, 1] },
        ]);
        let Import { glb, omitted } = model.import();
        assert_eq!(
            omitted,
            BTreeSet::from([
                Omission::PointsAndLines,
                Omission::CollapsedMeshes,
                Omission::Skinning,
                Omission::MorphTargets,
                Omission::Cameras,
                Omission::VertexColors,
                Omission::CutOuts,
                Omission::Extension("KHR_lights_punctual".into()),
            ])
        );
        assert_eq!(faces(&glb).len(), 1);
    }

    #[test]
    fn a_model_that_is_not_whole_is_refused_with_its_reason() {
        let change = |path: &str, value: Value| {
            let mut model = Model::triangle();
            let (parent, key) = path.rsplit_once('/').unwrap();
            let parent = model.json.pointer_mut(parent).unwrap();
            match parent {
                Value::Array(list) => list[key.parse::<usize>().unwrap()] = value,
                _ => parent[key] = value,
            }
            model.refusal()
        };
        let textured = |image: Value| {
            let mut model = Model::triangle();
            model.json["images"] = json!([image]);
            model.json["textures"] = json!([{ "source": 0 }]);
            model.json["materials"] = json!([{ "normalTexture": { "index": 0 } }]);
            model.json["meshes"][0]["primitives"][0]["material"] = json!(0);
            model.refusal()
        };
        let attribute = "/meshes/0/primitives/0/attributes";
        for (refusal, reason) in [
            (
                change("/accessors/0/min", json!(vec![0; 17])),
                "accessor bounds",
            ),
            (
                change("/accessors/0/max", json!([0, [1], 0])),
                "accessor bounds",
            ),
            (
                change("/buffers/0/uri", json!("../../secrets.bin")),
                "another file",
            ),
            (
                change("/buffers/0/uri", json!("file:///etc/passwd")),
                "another file",
            ),
            (change("/buffers/0/uri", json!("%ff")), "another file"),
            (
                change("/buffers/0/byteLength", json!(1_u64 << 40)),
                "cut short",
            ),
            (
                textured(json!({ "uri": "https://example.com/a.png" })),
                "another file",
            ),
            (
                textured(json!({ "bufferView": 0, "mimeType": "image/png" })),
                "PNG and JPEG",
            ),
            (textured(json!({ "bufferView": 0 })), "PNG and JPEG"),
            (textured(json!({})), "no data"),
            (
                change("/nodes/0/children", json!([0])),
                "more than one parent",
            ),
            (
                change("/scenes/0/nodes", json!([0, 0])),
                "more than one parent",
            ),
            (change("/nodes/0/children", json!([7])), "malformed"),
            (
                change("/nodes/0/scale", json!([1, 1e300, 1])),
                "unusable transform",
            ),
            (
                change("/nodes/0/rotation", json!([0, 0, 0, 0])),
                "unusable transform",
            ),
            (
                change("/nodes/0/translation", json!([1e20, 0, 0])),
                "out of reach",
            ),
            (
                change(&format!("{attribute}/POSITION"), json!(99)),
                "does not have",
            ),
            (
                change(&format!("{attribute}/NORMAL"), json!(99)),
                "malformed",
            ),
            (
                change(&format!("{attribute}/NORMAL"), json!(2)),
                "wrong type",
            ),
            (
                change("/meshes/0/primitives/0/indices", json!(0)),
                "wrong type",
            ),
            (
                change("/accessors/0/count", json!(1000)),
                "outside the file",
            ),
            (
                change("/accessors/0/count", json!(u64::MAX)),
                "outside the file",
            ),
            (change("/accessors/0/count", json!(0)), "outside the file"),
            (change("/accessors/1/count", json!(2)), "differ in length"),
            (
                change("/accessors/0/byteOffset", json!(u64::MAX)),
                "outside the file",
            ),
            (
                change("/bufferViews/0/byteOffset", json!(u64::MAX)),
                "outside the file",
            ),
            (
                change("/bufferViews/0/byteStride", json!(4)),
                "outside the file",
            ),
            (
                change("/extensionsRequired", json!(["KHR_draco_mesh_compression"])),
                "KHR_draco",
            ),
            (
                change("/meshes/0/primitives/0/mode", json!(0)),
                "nothing to draw",
            ),
            (change("/scenes", json!([])), "malformed"),
        ] {
            assert!(refusal.contains(reason), "{refusal:?} is not {reason:?}");
        }

        let mut model = Model::triangle();
        let past = model.indices(&[0, 1, 3]);
        model.json["meshes"][0]["primitives"][0]["indices"] = json!(past);
        assert!(model.refusal().contains("does not have"));
        let mut model = Model::triangle();
        model.bin[..4].copy_from_slice(&f32::NAN.to_le_bytes());
        assert!(model.refusal().contains("nowhere"));
    }

    #[test]
    fn a_small_file_cannot_ask_for_more_than_the_budget() {
        let refusal = |model: &Model, mut budget| match import_within(
            &model.glb(),
            &Siblings::new(),
            &mut budget,
        ) {
            Ok(_) => panic!("over budget and read"),
            Err(error) => format!("{error:#}"),
        };
        // One triangle, stored once and drawn by ten nodes.
        let mut model = Model::triangle();
        model.json["nodes"] = json!(vec![json!({ "mesh": 0 }); 10]);
        model.json["scenes"][0]["nodes"] = json!((0..10).collect::<Vec<_>>());
        let exact = || Budget {
            nodes: 10,
            draws: 10,
            vertices: 3,
            indices: 3,
            drawn: 60,
            encoded: 0,
            pixels: 0,
        };
        let mut left = exact();
        assert!(import_within(&model.glb(), &Siblings::new(), &mut left).is_ok());
        let cost = exact().minus(left).unwrap();
        let after_hit = exact().minus(cost).unwrap();
        assert!(after_hit.minus(cost).is_err());
        for (budget, what) in [
            (
                Budget {
                    nodes: 9,
                    ..exact()
                },
                "nodes",
            ),
            (
                Budget {
                    draws: 9,
                    ..exact()
                },
                "parts",
            ),
            (
                Budget {
                    vertices: 2,
                    ..exact()
                },
                "vertices",
            ),
            (
                Budget {
                    indices: 2,
                    ..exact()
                },
                "triangles",
            ),
            (
                Budget {
                    drawn: 59,
                    ..exact()
                },
                "triangles",
            ),
        ] {
            assert!(refusal(&model, budget).contains(what));
        }

        let mut model = Model::triangle();
        let bytes = png(image::RgbaImage::new(64, 64));
        let picture = model.view(&bytes);
        let wide = model.view(&png(image::RgbaImage::new(MAX_TEXTURE_SIDE + 1, 1)));
        model.json["images"] = json!([{ "bufferView": picture, "mimeType": "image/png" }]);
        model.json["textures"] = json!([{ "source": 0 }]);
        model.json["materials"] = json!([{ "normalTexture": { "index": 0 } }]);
        model.json["meshes"][0]["primitives"][0]["material"] = json!(0);
        let pixels = |pixels| Budget {
            pixels,
            ..Budget::default()
        };
        assert!(import_within(&model.glb(), &Siblings::new(), &mut pixels(64 * 64)).is_ok());
        assert!(refusal(&model, pixels(64 * 64 - 1)).contains("pixels"));
        // Two distinct images can point at the same encoded bytes.
        model.add("images", model.json["images"][0].clone());
        model.add("textures", json!({ "source": 1 }));
        model.json["materials"][0]["emissiveTexture"] = json!({ "index": 1 });
        let budget = Budget {
            encoded: bytes.len(),
            ..Budget::default()
        };
        assert!(refusal(&model, budget).contains("encoded texture data"));
        model.json["images"][0]["bufferView"] = json!(wide);
        assert!(refusal(&model, Budget::default()).contains("texture image"));
    }

    #[test]
    fn a_chain_of_nodes_as_deep_as_the_budget_is_read() {
        let mut model = Model::triangle();
        let depth = Budget::default().nodes;
        let mut nodes: Vec<Value> = (1..depth).map(|i| json!({ "children": [i] })).collect();
        nodes.push(json!({ "mesh": 0 }));
        model.json["nodes"] = json!(nodes);
        assert_eq!(model.import().glb.nodes.len(), depth);
        // Closing the chain into a ring gives its first node a second parent.
        model.json["nodes"][depth - 1]["children"] = json!([0]);
        assert!(model.refusal().contains("more than one parent"));
    }

    #[test]
    fn a_damaged_file_is_refused_or_read_but_never_panics() {
        let mut model = Model::triangle();
        let view = model.view(&png(image::RgbaImage::new(2, 2)));
        let indices = model.indices(&[0, 1, 2]);
        model.json["images"] = json!([{ "bufferView": view, "mimeType": "image/png" }]);
        model.json["textures"] = json!([{ "source": 0 }]);
        model.json["materials"] = json!([{ "normalTexture": { "index": 0 } }]);
        model.json["meshes"][0]["primitives"][0]["material"] = json!(0);
        model.json["meshes"][0]["primitives"][0]["indices"] = json!(indices);
        let whole = model.glb();
        assert!(from_slice(&whole).is_ok());
        for length in 0..whole.len() {
            assert!(from_slice(&whole[..length]).is_err());
        }
        for at in 0..whole.len() {
            for byte in [0x00, 0x7f, 0xff, b'9', b'-', whole[at] ^ 1] {
                let mut damaged = whole.clone();
                damaged[at] = byte;
                let _ = from_slice(&damaged);
            }
        }
    }

    #[test]
    fn a_stream_reads_like_its_bytes_and_shares_the_venue_budget() {
        let glb = Model::triangle().glb();
        let mut budget = Budget {
            vertices: 3,
            ..Budget::default()
        };
        assert_eq!(
            read(&*glb, &mut budget).unwrap().glb.bounds(),
            from_slice(&glb).unwrap().glb.bounds()
        );
        assert!(from_slice_within(&glb, &mut budget).is_err());
    }
}
