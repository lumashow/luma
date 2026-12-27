//! The node tree is kept rather than flattened because fixture articulation is
//! expressed in it — `arm` takes pan and `head` takes tilt. It lives below the
//! renderer because the socket catalog measures the same files the renderer
//! draws, and one decoder is what keeps the two measurements one number.

use std::collections::HashMap;
use std::ops::Deref;
use std::path::Path;
use std::sync::Arc;

use glam::{Mat4, Vec2, Vec3, Vec4};

pub mod compose;
pub mod export;
pub mod import;
pub mod three_ds;

/// Interleaved position + normal + texture coordinates + tangent basis.
#[repr(C)]
#[derive(Debug, Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Vertex {
    pub position: [f32; 3],
    /// Model-space normal, unit length.
    pub normal: [f32; 3],
    /// The `TEXCOORD` set the material's maps are laid out on, or zero when the
    /// primitive carries none.
    pub uv: [f32; 2],
    /// Unit tangent xyz and bitangent handedness in w. Generated when glTF
    /// omits `TANGENT` so normal maps never depend on an optional attribute.
    pub tangent: [f32; 4],
}

/// Cloning shares the data: both buffers are `Arc`s, so a cached mesh is
/// handed to a frame for the price of two refcounts.
#[derive(Clone)]
pub struct MeshData {
    /// The live renderer uses this to retain GPU buffers across resolved
    /// frames. Geometry with one key must never change during a renderer's
    /// lifetime; a changed asset therefore needs a changed key.
    pub key: String,
    pub vertices: Arc<[Vertex]>,
    pub indices: Arc<[u32]>,
}

/// A decoded `baseColorTexture`, sRGB-encoded RGBA8, tightly packed.
#[derive(Clone)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    /// `width * height * 4` bytes, sRGB-encoded (the GPU decodes on sample).
    pub rgba: Arc<[u8]>,
}

#[derive(Debug, Clone, Copy)]
pub struct Material {
    /// glTF `baseColorFactor`, already linear. Multiplied by the primitive's
    /// base-colour texture when it has one, as glTF specifies.
    pub base_color: Vec3,
    /// glTF `metallicFactor`.
    pub metallic: f32,
    /// glTF `roughnessFactor`.
    pub roughness: f32,
    /// glTF `emissiveFactor`, added to the shaded result unlit.
    pub emissive: Vec3,
    /// Scalar applied to the tangent-space normal map's XY channels.
    pub normal_scale: f32,
    /// Strength of the occlusion map's red channel on ambient contribution.
    pub occlusion_strength: f32,
    /// Set on a flat LED panel's face: the fields above are its LEDs', and
    /// the shader paints them on with the gap between them.
    pub led: Option<LedFace>,
    /// Set on a lamp's lit face: `emissive` is its radiance straight out,
    /// and to the side the face is as bright as the light its beam throws
    /// there.
    pub beam: Option<Beam>,
    /// Set on glass: light passes through it.
    pub glass: Option<Glass>,
}

/// What a see-through material lets past: glTF's transmission, or its alpha
/// blending.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Glass {
    /// The share of the light that is not reflected: the transmission factor
    /// of tinted glass, or how much an alpha-blended colour leaves uncovered
    /// at a texture alpha of 1.
    pub share: f32,
    /// Whether it is an alpha-blended colour. Its alpha says how much light
    /// passes and its colour's hue which; tinted glass's colour says both.
    pub blended: bool,
    /// Whether light crosses it twice on its way through: a pane modelled as
    /// a closed box, whose two faces share the tint between them.
    pub closed: bool,
}

impl Material {
    /// What one crossing of this material's surface leaves of light, where
    /// its base colour texture reads `texel` (linear). The shader's copy is
    /// `glass_through` (`scene.wgsl`).
    pub fn through(&self, texel: Vec4) -> Vec3 {
        let Some(glass) = self.glass else {
            return Vec3::ZERO;
        };
        let color = self.base_color * texel.truncate();
        let tint = if glass.blended {
            // Black has no hue: it lets through less of every colour.
            let most = color.max_element();
            let hue = if most > 0.0 { color / most } else { Vec3::ONE };
            hue * (1.0 - (1.0 - glass.share) * texel.w)
        } else {
            color * glass.share
        };
        if glass.closed {
            tint.powf(0.5)
        } else {
            tint
        }
    }
}

/// The beam a lamp's lit face throws. What faces along `axis` is the face;
/// a rim turned side-on to it gives no light.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Beam {
    /// Which way the beam leaves, world space, unit.
    pub axis: Vec3,
    /// Cosine of the beam's half angle, as a cone has it.
    pub cos_beam: f32,
    /// Cosine of the field's half angle.
    pub cos_field: f32,
}

/// A flat LED panel's face, which the shader paints from its layout (see
/// [`luma_fixture::LedPattern`]): sharp LEDs with dark gaps while they are
/// larger than a pixel, and their area-weighted average colour once they
/// are not. The mesh's `uv` is the place on the pattern, in LED pitches.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LedFace {
    pub pattern: luma_fixture::LedPattern,
    /// What shows between the LEDs, linear.
    pub gap_color: Vec3,
    pub gap_metallic: f32,
    pub gap_roughness: f32,
}

impl Default for Material {
    /// three's `MeshStandardMaterial` defaults, which is what a mesh with no
    /// glTF material gets.
    fn default() -> Self {
        Self {
            base_color: Vec3::ONE,
            metallic: 0.0,
            roughness: 1.0,
            emissive: Vec3::ZERO,
            normal_scale: 1.0,
            occlusion_strength: 1.0,
            led: None,
            beam: None,
            glass: None,
        }
    }
}

#[derive(Clone)]
pub struct Primitive {
    pub vertices: Arc<[Vertex]>,
    pub indices: Arc<[u32]>,
    pub material: Material,
    /// The glTF material's name, which `luma_render::materials` matches a
    /// preset against.
    pub material_name: Option<String>,
    /// Index into [`Glb::images`] of the `baseColorTexture`, if any. A resource
    /// reference, so it lives beside the material constants rather than in
    /// them: the frame re-indexes it into its own image table.
    pub base_color_image: Option<usize>,
    /// Linear normal map image.
    pub normal_image: Option<usize>,
    /// Linear packed map: green roughness, blue metallic.
    pub metallic_roughness_image: Option<usize>,
    /// Linear occlusion map image; red is visibility.
    pub occlusion_image: Option<usize>,
    /// sRGB emissive map image.
    pub emissive_image: Option<usize>,
}

/// One glTF node. Names matter: fixture articulation hangs off `arm`/`head`.
#[derive(Clone)]
pub struct Node {
    pub name: Option<String>,
    /// Index of the parent node, always lower than this node's own.
    pub parent: Option<usize>,
    /// Transform relative to the parent.
    pub local: Mat4,
    pub primitives: Vec<usize>,
}

pub struct Glb {
    /// Topologically ordered: a parent always precedes its children.
    pub nodes: Vec<Node>,
    pub primitives: Vec<Primitive>,
    pub images: Vec<Image>,
    /// [`Self::bounds`], measured once. The walk is over every vertex of the
    /// file, and frame assembly asks for it once per fixture and once per
    /// piece, every frame, for an answer that cannot change: a loaded GLB is
    /// immutable.
    measured: std::sync::OnceLock<(Vec3, Vec3)>,
    /// [`Self::node_bounds`], measured once for the same reason.
    node_measured: std::sync::OnceLock<Vec<Option<(Vec3, Vec3)>>>,
    /// [`Self::indices`] of a mirrored copy, wound once for all of them.
    mirrored: std::sync::OnceLock<Vec<Arc<[u32]>>>,
}

impl Glb {
    /// One mesh at the origin.
    #[must_use]
    pub fn solid(mesh: MeshData, material: Material) -> Self {
        let node = Node {
            name: None,
            parent: None,
            local: Mat4::IDENTITY,
            primitives: vec![0],
        };
        let primitive = Primitive {
            vertices: mesh.vertices,
            indices: mesh.indices,
            material,
            material_name: None,
            base_color_image: None,
            normal_image: None,
            metallic_roughness_image: None,
            occlusion_image: None,
            emissive_image: None,
        };
        Self {
            nodes: vec![node],
            primitives: vec![primitive],
            images: Vec::new(),
            measured: Default::default(),
            node_measured: Default::default(),
            mirrored: Default::default(),
        }
    }

    /// What its vertices, indices and decoded pixels take up in memory.
    #[must_use]
    pub fn bytes(&self) -> usize {
        let meshes = self
            .primitives
            .iter()
            .map(|p| size_of_val(&*p.vertices) + size_of_val(&*p.indices));
        let images = self.images.iter().map(|image| image.rgba.len());
        meshes.chain(images).sum()
    }

    /// Ordinary surfaces that give off light: the area of them, square metres,
    /// when it is too much of the model to be lamps, signs or screens. A
    /// model's maker sets this to keep its pictures from being dark, and here
    /// it lights the room for good.
    #[must_use]
    pub fn plain_glow(&self) -> Option<f32> {
        const LAMPS_M2: f32 = 20.0;
        const LAMPS_SHARE: f32 = 0.25;
        let (mut all, mut glowing) = (0.0, 0.0);
        for (node, world) in self
            .nodes
            .iter()
            .zip(self.world_matrices(Mat4::IDENTITY, &HashMap::new()))
        {
            for primitive in node.primitives.iter().map(|&p| &self.primitives[p]) {
                let at =
                    |i: u32| world.transform_point3(primitive.vertices[i as usize].position.into());
                let area: f32 = primitive
                    .indices
                    .chunks_exact(3)
                    .map(|t| (at(t[1]) - at(t[0])).cross(at(t[2]) - at(t[0])).length() / 2.0)
                    .sum();
                // A screen has a picture of its own to show. One that is the
                // surface's paint again is that same trick.
                let picture = primitive.emissive_image.is_some()
                    && primitive.emissive_image != primitive.base_color_image;
                all += area;
                if primitive.material.emissive.max_element() > 0.01 && !picture {
                    glowing += area;
                }
            }
        }
        (glowing > LAMPS_M2 && glowing > LAMPS_SHARE * all).then_some(glowing)
    }

    /// World matrices for every node, parents before children.
    #[must_use]
    pub fn world_matrices(&self, root: Mat4, overrides: &HashMap<usize, Mat4>) -> Vec<Mat4> {
        let mut out = Vec::with_capacity(self.nodes.len());
        for (i, node) in self.nodes.iter().enumerate() {
            let local = overrides.get(&i).copied().unwrap_or(node.local);
            let parent = node.parent.map_or(root, |p| out[p]);
            out.push(parent * local);
        }
        out
    }

    /// The triangles of a primitive, wound for a copy of the file that is
    /// `mirrored` or not: a mirror turns a face's winding around, and the
    /// shader tells its front by that.
    #[must_use]
    pub fn indices(&self, primitive: usize, mirrored: bool) -> Arc<[u32]> {
        if !mirrored {
            return Arc::clone(&self.primitives[primitive].indices);
        }
        let all = self.mirrored.get_or_init(|| {
            let indices = self.primitives.iter().map(|p| reversed(&p.indices));
            indices.collect()
        });
        Arc::clone(&all[primitive])
    }

    #[must_use]
    pub fn node_index(&self, name: &str) -> Option<usize> {
        self.nodes
            .iter()
            .position(|n| n.name.as_deref() == Some(name))
    }

    /// Axis-aligned bounds of every primitive under `root`, in root space.
    /// Mirrors three's `Box3.setFromObject`.
    #[must_use]
    pub fn bounds(&self) -> (Vec3, Vec3) {
        *self.measured.get_or_init(|| self.measure(Mat4::IDENTITY))
    }

    /// Bounds of one node's own primitives in that node's local space, or
    /// `None` for a node that draws nothing. The frame builder seats a lens
    /// on the front face of the `head` node with it.
    #[must_use]
    pub fn node_bounds(&self, node: usize) -> Option<(Vec3, Vec3)> {
        self.node_measured
            .get_or_init(|| {
                self.nodes
                    .iter()
                    .map(|node| {
                        let mut points = node
                            .primitives
                            .iter()
                            .flat_map(|&p| self.primitives[p].vertices.iter())
                            .map(|v| Vec3::from(v.position));
                        let first = points.next()?;
                        Some(points.fold((first, first), |(lo, hi), v| (lo.min(v), hi.max(v))))
                    })
                    .collect()
            })
            .get(node)
            .copied()
            .flatten()
    }

    /// Every triangle under a placement. Like [`Self::measure`], a walk of
    /// the whole file: the caller keeps what it learns.
    pub fn triangles(&self, root: Mat4) -> impl Iterator<Item = [Vec3; 3]> + '_ {
        let worlds = self.world_matrices(root, &HashMap::new());
        self.nodes
            .iter()
            .zip(worlds)
            .flat_map(move |(node, world)| {
                node.primitives.iter().flat_map(move |&p| {
                    let primitive = &self.primitives[p];
                    primitive.indices.chunks_exact(3).map(move |corners| {
                        [0, 1, 2].map(|i| {
                            let vertex = &primitive.vertices[corners[i] as usize];
                            world.transform_point3(Vec3::from(vertex.position))
                        })
                    })
                })
            })
    }

    /// Tight bounds under a placement. This visits every vertex, so the
    /// caller keeps the result for as long as the placement lasts.
    #[must_use]
    pub fn measure(&self, root: Mat4) -> (Vec3, Vec3) {
        let worlds = self.world_matrices(root, &HashMap::new());
        let mut lo = Vec3::splat(f32::INFINITY);
        let mut hi = Vec3::splat(f32::NEG_INFINITY);
        for (node, world) in self.nodes.iter().zip(&worlds) {
            for &p in &node.primitives {
                for v in self.primitives[p].vertices.iter() {
                    let w = world.transform_point3(Vec3::from(v.position));
                    lo = lo.min(w);
                    hi = hi.max(w);
                }
            }
        }
        if lo.x > hi.x {
            (Vec3::ZERO, Vec3::ZERO)
        } else {
            (lo, hi)
        }
    }
}

/// The catalog measures with it and the renderer's asset cache answers it, so
/// an assembly's layout ([`crate::catalog::assembly_placements`]) is one rule
/// whichever of the two is holding the meshes.
pub trait MeshBounds {
    fn bounds(&mut self, mesh: &str) -> anyhow::Result<(Vec3, Vec3)>;
}

/// Depth-first append. Pushing before recursing is what guarantees
/// `parent < child` in `nodes`, which the world-matrix pass relies on.
fn walk(
    node: &gltf::Node,
    parent: Option<usize>,
    buffers: &[gltf::buffer::Data],
    nodes: &mut Vec<Node>,
    primitives: &mut Vec<Primitive>,
) {
    let index = nodes.len();
    nodes.push(Node {
        name: node.name().map(str::to_owned),
        parent,
        local: Mat4::from_cols_array_2d(&node.transform().matrix()),
        primitives: Vec::new(),
    });
    if let Some(mesh) = node.mesh() {
        for prim in mesh.primitives() {
            if let Some(p) = read_primitive(&prim, buffers) {
                nodes[index].primitives.push(primitives.len());
                primitives.push(p);
            }
        }
    }
    for child in node.children() {
        walk(&child, Some(index), buffers, nodes, primitives);
    }
}

/// Triangles wound the other way.
fn reversed(indices: &[u32]) -> Arc<[u32]> {
    let (triangles, _) = indices.as_chunks::<3>();
    triangles.iter().flat_map(|&[a, b, c]| [a, c, b]).collect()
}

/// A box of `size` about the origin.
#[must_use]
pub fn box_mesh(size: Vec3) -> MeshData {
    let h = size / 2.0;
    let faces: [(Vec3, Vec3, Vec3); 6] = [
        (Vec3::X, Vec3::Y, Vec3::Z),
        (-Vec3::X, Vec3::Y, -Vec3::Z),
        (Vec3::Y, -Vec3::X, Vec3::Z),
        (-Vec3::Y, Vec3::X, Vec3::Z),
        (Vec3::Z, Vec3::X, Vec3::Y),
        (-Vec3::Z, -Vec3::X, Vec3::Y),
    ];
    let mut vertices = Vec::new();
    let mut indices = Vec::new();
    for (n, u, v) in faces {
        let centre = n * h.dot(n.abs());
        let (du, dv) = (u * h.dot(u.abs()), v * h.dot(v.abs()));
        let base = vertices.len() as u32;
        for (su, sv) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
            vertices.push(Vertex {
                position: (centre + du * su + dv * sv).to_array(),
                normal: n.to_array(),
                uv: [0.0, 0.0],
                tangent: u.extend(1.0).to_array(),
            });
        }
        indices.extend([base, base + 1, base + 2, base, base + 2, base + 3]);
    }
    MeshData {
        key: String::new(),
        vertices: vertices.into(),
        indices: indices.into(),
    }
}

/// Read a mesh the app ships. It follows the file's links to other files and
/// trusts its offsets and sizes, so a file from anywhere else goes through
/// [`import`].
pub fn load(path: &Path) -> anyhow::Result<Glb> {
    let (doc, buffers, images) = gltf::import(path)?;
    let mut primitives = Vec::new();
    let mut nodes: Vec<Node> = Vec::new();
    for scene in doc.scenes() {
        for node in scene.nodes() {
            walk(&node, None, &buffers, &mut nodes, &mut primitives);
        }
    }
    let images: Vec<Image> = images.iter().map(to_rgba8).collect();
    solidify(&mut primitives, &images);
    Ok(Glb {
        nodes,
        primitives,
        images,
        measured: std::sync::OnceLock::new(),
        node_measured: std::sync::OnceLock::new(),
        mirrored: std::sync::OnceLock::new(),
    })
}

/// Widen whatever channel layout the decoder produced to RGBA8. glTF images are
/// sRGB-encoded for base colour; the bytes pass through untouched.
fn to_rgba8(data: &gltf::image::Data) -> Image {
    use gltf::image::Format;
    let (stride, alpha) = match data.format {
        Format::R8 => (1, false),
        Format::R8G8 => (2, false),
        Format::R8G8B8 => (3, false),
        Format::R8G8B8A8 => (4, true),
        // 16-bit and float images do not occur in the stage library; a flat
        // white stands in rather than mis-decoding one silently.
        _ => {
            return Image {
                width: 1,
                height: 1,
                rgba: Arc::from([255; 4]),
            };
        }
    };
    let mut rgba = Vec::with_capacity((data.width * data.height * 4) as usize);
    for px in data.pixels.chunks_exact(stride) {
        // One or two channels are greyscale (+ alpha), so red replicates.
        let (r, g, b) = if stride < 3 {
            (px[0], px[0], px[0])
        } else {
            (px[0], px[1], px[2])
        };
        rgba.extend([r, g, b, if alpha { px[3] } else { 255 }]);
    }
    Image {
        width: data.width,
        height: data.height,
        rgba: Arc::from(rgba),
    }
}

/// Faces meeting at less than this share a smoothed normal; a sharper edge
/// stays hard. Wide enough to round a 12-sided knob or a tube, narrow enough
/// that a cabinet's 90 degree corners and 45 degree chamfers stay crisp.
const CREASE_DEG: f32 = 40.0;

/// Corners meeting at one point beyond which each keeps its own face's normal.
/// Every corner looks at all the others around its point, so the work there
/// grows with their square.
const MAX_SMOOTHED_CORNERS: usize = 256;

type Creased = (Vec<[f32; 3]>, Vec<[f32; 2]>, Vec<[f32; 3]>, Vec<u32>);

/// Every `stage_lab` GLB is such a primitive (a `SketchUp` export). Drawing
/// them flat-shaded, as three's `GLTFLoader` does, facets every platter, knob,
/// foot and truss tube; averaging every face that shares a vertex instead turns
/// a cabinet into a lit blob. A crease angle is the standard middle: faces are
/// welded by position, and a corner averages only the faces around it that are
/// within the crease of its own face. A vertex whose corners disagree is split,
/// so the result is a new vertex list with the input's UVs carried over.
fn creased_normals(positions: &[[f32; 3]], uvs: &[[f32; 2]], indices: &[u32]) -> Creased {
    let cos_crease = CREASE_DEG.to_radians().cos();
    let unit_faces: Vec<Vec3> = indices
        .chunks_exact(3)
        .map(|t| {
            let [a, b, c] = [t[0], t[1], t[2]].map(|i| Vec3::from(positions[i as usize]));
            (b - a).cross(c - a).normalize_or_zero()
        })
        .collect();
    // Each corner's contribution is weighted by its angle, so how a quad was
    // split into triangles does not tilt the average.
    let corner_angle = |corner: usize| {
        let t = corner / 3 * 3;
        let at = |k: usize| Vec3::from(positions[indices[t + (corner - t + k) % 3] as usize]);
        (at(1) - at(0)).angle_between(at(2) - at(0))
    };
    // Weld by position: SketchUp splits vertices along every face boundary,
    // smooth or not, so shared indices alone say nothing about smoothness.
    let quantize = |p: [f32; 3]| p.map(|c| (c * 1e5).round() as i64);
    let mut welded: HashMap<[i64; 3], Vec<usize>> = HashMap::new();
    for (corner, &vertex) in indices.iter().enumerate() {
        welded
            .entry(quantize(positions[vertex as usize]))
            .or_default()
            .push(corner);
    }
    let mut out_positions = Vec::new();
    let mut out_uvs = Vec::new();
    let mut out_normals = Vec::new();
    let mut out_indices = Vec::with_capacity(indices.len());
    let mut seen: HashMap<(u32, [i32; 3]), u32> = HashMap::new();
    for (corner, &vertex) in indices.iter().enumerate() {
        let own = unit_faces[corner / 3];
        let around = &welded[&quantize(positions[vertex as usize])];
        let around = if around.len() <= MAX_SMOOTHED_CORNERS {
            &around[..]
        } else {
            &[]
        };
        let normal = around
            .iter()
            .filter(|&&other| own.dot(unit_faces[other / 3]) >= cos_crease)
            .map(|&other| unit_faces[other / 3] * corner_angle(other))
            .sum::<Vec3>()
            .try_normalize()
            .unwrap_or(if own == Vec3::ZERO { Vec3::Z } else { own });
        let key = (vertex, normal.to_array().map(|c| (c * 1e4).round() as i32));
        let index = *seen.entry(key).or_insert_with(|| {
            out_positions.push(positions[vertex as usize]);
            out_uvs.push(uvs[vertex as usize]);
            out_normals.push(normal.to_array());
            (out_positions.len() - 1) as u32
        });
        out_indices.push(index);
    }
    (out_positions, out_uvs, out_normals, out_indices)
}

/// Generate a stable tangent frame using the glTF reference accumulation
/// method. Degenerate/missing UVs receive a deterministic normal-orthogonal
/// tangent, which keeps neutral normal maps neutral instead of producing NaNs.
fn generated_tangents(
    positions: &[[f32; 3]],
    normals: &[[f32; 3]],
    uvs: &[[f32; 2]],
    indices: &[u32],
) -> Vec<[f32; 4]> {
    let mut tangent = vec![Vec3::ZERO; positions.len()];
    let mut bitangent = vec![Vec3::ZERO; positions.len()];
    for triangle in indices.chunks_exact(3) {
        let [a, b, c] = [
            triangle[0] as usize,
            triangle[1] as usize,
            triangle[2] as usize,
        ];
        let [pa, pb, pc] = [
            Vec3::from(positions[a]),
            Vec3::from(positions[b]),
            Vec3::from(positions[c]),
        ];
        let [ta, tb, tc] = [Vec2::from(uvs[a]), Vec2::from(uvs[b]), Vec2::from(uvs[c])];
        let [edge1, edge2] = [pb - pa, pc - pa];
        let [duv1, duv2] = [tb - ta, tc - ta];
        let determinant = duv1.x * duv2.y - duv1.y * duv2.x;
        if determinant.abs() <= 1e-10 {
            continue;
        }
        let reciprocal = determinant.recip();
        let s = (edge1 * duv2.y - edge2 * duv1.y) * reciprocal;
        let t = (edge2 * duv1.x - edge1 * duv2.x) * reciprocal;
        for index in [a, b, c] {
            tangent[index] += s;
            bitangent[index] += t;
        }
    }
    normals
        .iter()
        .zip(tangent)
        .zip(bitangent)
        .map(|((&normal, tangent), bitangent)| {
            let normal = Vec3::from(normal).try_normalize().unwrap_or(Vec3::Z);
            let fallback = if normal.z.abs() < 0.999 {
                normal.cross(Vec3::Z).normalize()
            } else {
                normal.cross(Vec3::Y).normalize()
            };
            let tangent = (tangent - normal * normal.dot(tangent))
                .try_normalize()
                .unwrap_or(fallback);
            let handedness = if normal.cross(tangent).dot(bitangent) < 0.0 {
                -1.0
            } else {
                1.0
            };
            tangent.extend(handedness).to_array()
        })
        .collect()
}

/// The whole triangles a primitive's corners spell, or `None` when they spell
/// none: a primitive of points or lines, or fewer than three corners.
fn triangles(mode: gltf::mesh::Mode, mut corners: Vec<u32>) -> Option<Vec<u32>> {
    use gltf::mesh::Mode;
    let triangles = match mode {
        Mode::Triangles => {
            corners.truncate(corners.len() / 3 * 3);
            corners
        }
        Mode::TriangleStrip => corners
            .windows(3)
            .enumerate()
            .flat_map(|(i, t)| [t[0], t[1 + i % 2], t[2 - i % 2]])
            .collect(),
        Mode::TriangleFan => corners
            .windows(2)
            .skip(1)
            .flat_map(|t| [t[0], t[1], corners[0]])
            .collect(),
        Mode::Points | Mode::Lines | Mode::LineLoop | Mode::LineStrip => return None,
    };
    (!triangles.is_empty()).then_some(triangles)
}

/// A material's maps, each with the `TEXCOORD` set it is laid out on.
struct Maps<'a> {
    base_color: Option<(u32, gltf::Texture<'a>)>,
    normal: Option<(u32, gltf::Texture<'a>)>,
    metallic_roughness: Option<(u32, gltf::Texture<'a>)>,
    occlusion: Option<(u32, gltf::Texture<'a>)>,
    emissive: Option<(u32, gltf::Texture<'a>)>,
}

impl<'a> Maps<'a> {
    fn of(material: &gltf::Material<'a>) -> Self {
        let pbr = material.pbr_metallic_roughness();
        let info = |map: gltf::texture::Info<'a>| (map.tex_coord(), map.texture());
        Self {
            base_color: pbr.base_color_texture().map(info),
            normal: material
                .normal_texture()
                .map(|map| (map.tex_coord(), map.texture())),
            metallic_roughness: pbr.metallic_roughness_texture().map(info),
            occlusion: material
                .occlusion_texture()
                .map(|map| (map.tex_coord(), map.texture())),
            emissive: material.emissive_texture().map(info),
        }
    }

    fn iter(&self) -> impl Iterator<Item = &(u32, gltf::Texture<'a>)> {
        [
            &self.base_color,
            &self.normal,
            &self.metallic_roughness,
            &self.occlusion,
            &self.emissive,
        ]
        .into_iter()
        .flatten()
    }

    /// The one set a [`Vertex`] carries: the base colour's, or the first of
    /// the others'. A map laid out on another set is left off, since sampling
    /// it here would smear it.
    fn uv_set(&self) -> u32 {
        self.iter().next().map_or(0, |&(set, _)| set)
    }
}

fn read_primitive(
    prim: &gltf::Primitive,
    buffers: &[impl Deref<Target = [u8]>],
) -> Option<Primitive> {
    let material = prim.material();
    let maps = Maps::of(&material);
    let uv_set = maps.uv_set();
    let reader = prim.reader(|b| Some(&*buffers[b.index()]));
    let positions: Vec<[f32; 3]> = reader.read_positions()?.collect();
    let corners: Vec<u32> = match reader.read_indices() {
        Some(i) => i.into_u32().collect(),
        None => (0..positions.len() as u32).collect(),
    };
    let indices = triangles(prim.mode(), corners)?;
    let uvs: Vec<[f32; 2]> = match reader.read_tex_coords(uv_set) {
        Some(t) => t.into_f32().collect(),
        None => vec![[0.0, 0.0]; positions.len()],
    };
    let authored: Option<Vec<[f32; 3]>> = reader.read_normals().map(|normals| {
        normals
            .map(|n| Vec3::from(n).try_normalize().unwrap_or(Vec3::Z).to_array())
            .collect()
    });
    // glTF has the authored tangents ignored where the normals are missing,
    // and the creased vertices no longer line up with them.
    let authored_tangents: Option<Vec<[f32; 4]>> = authored
        .as_ref()
        .zip(reader.read_tangents())
        .and_then(|(normals, tangents)| {
            normals
                .iter()
                .zip(tangents)
                .map(|(&normal, [x, y, z, w])| {
                    let (normal, tangent) = (Vec3::from(normal), Vec3::new(x, y, z));
                    let tangent = (tangent - normal * normal.dot(tangent)).try_normalize()?;
                    Some(tangent.extend(if w < 0.0 { -1.0 } else { 1.0 }).to_array())
                })
                .collect()
        });
    let (positions, uvs, normals, indices) = match authored {
        Some(normals) => (positions, uvs, normals, indices),
        None => creased_normals(&positions, &uvs, &indices),
    };
    let tangents = authored_tangents
        .unwrap_or_else(|| generated_tangents(&positions, &normals, &uvs, &indices));

    let pbr = material.pbr_metallic_roughness();
    let glass = see_through(&material, || closed(&positions, &indices));
    let image = |map: Option<(u32, gltf::Texture)>| {
        map.filter(|&(set, _)| set == uv_set)
            .map(|(_, texture)| texture.source().index())
    };
    Some(Primitive {
        vertices: positions
            .into_iter()
            .zip(normals)
            .zip(uvs)
            .zip(tangents)
            .map(|(((position, normal), uv), tangent)| Vertex {
                position,
                normal,
                uv,
                tangent,
            })
            .collect::<Vec<_>>()
            .into(),
        indices: indices.into(),
        base_color_image: image(maps.base_color),
        normal_image: image(maps.normal),
        metallic_roughness_image: image(maps.metallic_roughness),
        occlusion_image: image(maps.occlusion),
        emissive_image: image(maps.emissive),
        material_name: material.name().map(str::to_owned),
        material: Material {
            base_color: Vec4::from(pbr.base_color_factor()).truncate(),
            metallic: pbr.metallic_factor(),
            roughness: pbr.roughness_factor(),
            emissive: Vec3::from(material.emissive_factor()),
            normal_scale: material.normal_texture().map_or(1.0, |map| map.scale()),
            occlusion_strength: material
                .occlusion_texture()
                .map_or(1.0, |map| map.strength()),
            led: None,
            beam: None,
            glass,
        },
    })
}

/// Make solid what is only exported as see-through: a material set to blend
/// whose colour and texture leave nothing uncovered.
fn solidify(primitives: &mut [Primitive], images: &[Image]) {
    let mut covers: HashMap<usize, bool> = HashMap::new();
    for primitive in primitives {
        let material = &mut primitive.material;
        let covered = material
            .glass
            .is_some_and(|glass| glass.blended && glass.share == 0.0)
            && primitive.base_color_image.is_none_or(|at| {
                *covers.entry(at).or_insert_with(|| {
                    let (texels, _) = images[at].rgba.as_chunks::<4>();
                    texels.iter().all(|texel| texel[3] == u8::MAX)
                })
            });
        if covered {
            material.glass = None;
        }
    }
}

/// What `material` lets light through, if it does. A cut-out (`MASK`) is
/// solid here.
fn see_through(material: &gltf::Material, closed: impl Fn() -> bool) -> Option<Glass> {
    let transmission = material
        .transmission()
        .map_or(0.0, |glass| glass.transmission_factor());
    if transmission > 0.0 {
        return Some(Glass {
            share: transmission.min(1.0),
            blended: false,
            closed: closed(),
        });
    }
    let alpha = material.pbr_metallic_roughness().base_color_factor()[3];
    (material.alpha_mode() == gltf::material::AlphaMode::Blend).then(|| Glass {
        share: (1.0 - alpha).clamp(0.0, 1.0),
        blended: true,
        closed: closed(),
    })
}

/// Whether triangles enclose a volume: every edge is walked once each way.
fn closed(positions: &[[f32; 3]], indices: &[u32]) -> bool {
    let mut open: HashMap<[[u32; 3]; 2], i32> = HashMap::new();
    let corner = |i: u32| positions[i as usize].map(|x| (x + 0.0).to_bits());
    for tri in indices.chunks_exact(3) {
        for k in 0..3 {
            let (a, b) = (corner(tri[k]), corner(tri[(k + 1) % 3]));
            if a == b {
                continue;
            }
            let (edge, way) = if a < b { ([a, b], 1) } else { ([b, a], -1) };
            *open.entry(edge).or_default() += way;
        }
    }
    !open.is_empty() && open.values().all(|&walked| walked == 0)
}

#[cfg(test)]
mod tests {
    use glam::{Vec3, Vec4};

    use super::{closed, creased_normals, generated_tangents, Glass, Material};

    #[test]
    fn glowing_walls_are_told_from_a_lamp() {
        let model = |size: f32, emissive: Vec3| {
            let material = Material {
                emissive,
                ..Material::default()
            };
            Glb::solid(super::box_mesh(Vec3::splat(size)), material)
        };
        assert!(model(8.0, Vec3::splat(0.1)).plain_glow().is_some());
        assert_eq!(model(8.0, Vec3::ZERO).plain_glow(), None);
        assert_eq!(model(0.5, Vec3::ONE).plain_glow(), None);
    }

    /// A pane modelled as a sheet and one modelled as a box tint light alike.
    #[test]
    fn a_boxed_pane_tints_as_a_sheet_does() {
        let corner = |i: u32| [i & 1, i >> 1 & 1, i >> 2].map(|x| x as f32);
        let corners: Vec<[f32; 3]> = (0..8).map(corner).collect();
        let quads: [[u32; 4]; 6] = [
            [0, 2, 3, 1],
            [4, 5, 7, 6],
            [0, 1, 5, 4],
            [2, 6, 7, 3],
            [0, 4, 6, 2],
            [1, 3, 7, 5],
        ];
        let triangles: Vec<u32> = quads
            .iter()
            .flat_map(|&[a, b, c, d]| [a, b, c, a, c, d])
            .collect();
        assert!(closed(&corners, &triangles));
        assert!(!closed(&corners, &triangles[..30]));

        for blended in [false, true] {
            let pane = |closed: bool| Material {
                base_color: Vec3::new(0.8, 0.2, 0.05),
                glass: Some(Glass {
                    share: 0.6,
                    blended,
                    closed,
                }),
                ..Material::default()
            };
            let (sheet, face) = (
                pane(false).through(Vec4::ONE),
                pane(true).through(Vec4::ONE),
            );
            assert!((face * face - sheet).length() < 1e-5);
            assert!(sheet.x > sheet.y && sheet.y > sheet.z && sheet.x <= 0.6 + 1e-6);
        }
        assert_eq!(Material::default().through(Vec4::ONE), Vec3::ZERO);

        // Smoked glass: black, and as clear as its alpha says.
        let smoked = Material {
            base_color: Vec3::ZERO,
            glass: Some(Glass {
                share: 0.6,
                blended: true,
                closed: false,
            }),
            ..Material::default()
        };
        assert_eq!(smoked.through(Vec4::ONE), Vec3::splat(0.6));
    }

    use super::Glb;

    #[test]
    fn creased_normals_smooth_shallow_folds_and_keep_hard_edges() {
        let fold = |z: f32| {
            let positions = [
                [-1.0, 0.0, z],
                [0.0, 0.0, 0.0],
                [0.0, 1.0, 0.0],
                [-1.0, 1.0, z],
                [0.0, 0.0, 0.0],
                [1.0, 0.0, z],
                [1.0, 1.0, z],
                [0.0, 1.0, 0.0],
            ];
            let indices = [0, 1, 2, 0, 2, 3, 4, 5, 6, 4, 6, 7];
            let (positions, _, normals, _) = creased_normals(&positions, &[[0.0; 2]; 8], &indices);
            let seam: Vec<_> = positions
                .iter()
                .zip(&normals)
                .filter(|(p, _)| p[0] == 0.0)
                .map(|(_, n)| *n)
                .collect();
            seam
        };
        // 0.2 rise over 1: each face is 11 degrees off flat.
        assert!(fold(0.2).iter().all(|n| (n[2] - 1.0).abs() < 1e-5));
        // A 90 degree ridge: the seam carries each face's own normal.
        assert!(fold(1.0).iter().all(|n| n[0].abs() > 0.7));
    }

    /// Smoothed over all its faces, the tip would take their number squared.
    #[test]
    fn a_point_every_face_shares_does_not_cost_its_square() {
        let count = 20_000_u32;
        let mut positions = vec![[0.0, 0.0, 1.0]];
        positions.extend((0..count).map(|i| {
            let turn = std::f32::consts::TAU * i as f32 / count as f32;
            [turn.cos(), turn.sin(), 0.0]
        }));
        let indices: Vec<u32> = (0..count)
            .flat_map(|i| [0, 1 + i, 1 + (i + 1) % count])
            .collect();
        let uvs = vec![[0.0; 2]; positions.len()];
        let (_, _, normals, _) = creased_normals(&positions, &uvs, &indices);
        // Up and out, like the cone they lie on.
        assert!(normals.iter().all(|n| n[2] > 0.5));
    }

    #[test]
    fn generated_tangents_pin_orientation_and_uv_handedness() {
        let positions = [
            [-1.0, -1.0, 0.0],
            [1.0, -1.0, 0.0],
            [1.0, 1.0, 0.0],
            [-1.0, 1.0, 0.0],
        ];
        let normals = [[0.0, 0.0, 1.0]; 4];
        let indices = [0, 1, 2, 0, 2, 3];
        let standard = generated_tangents(
            &positions,
            &normals,
            &[[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]],
            &indices,
        );
        assert!(standard.iter().all(|t| *t == [1.0, 0.0, 0.0, 1.0]));

        let mirrored_uv = generated_tangents(
            &positions,
            &normals,
            &[[1.0, 0.0], [0.0, 0.0], [0.0, 1.0], [1.0, 1.0]],
            &indices,
        );
        assert!(mirrored_uv.iter().all(|t| *t == [-1.0, 0.0, 0.0, -1.0]));
    }
}
