//! The glass on a stage, as the bake's rays cross it: each takes the colour
//! of every pane on its way (`Material::through`).
use std::sync::Arc;

use glam::{Mat4, UVec2, Vec2, Vec3, Vec4};
use luma_scene::bvh::{Ray, TriMesh};
use luma_scene::mesh::{Image, Material, Vertex};

/// A glass draw, for the bake to read on its own thread.
pub(crate) struct Pane {
    pub model: Mat4,
    pub vertices: Arc<[Vertex]>,
    pub indices: Arc<[u32]>,
    pub material: Material,
    pub image: Option<Image>,
}

/// A texture is brought down to at most this many texels a side: a ray
/// stands for a cone of light, and a disc's sun for a square metre of window.
const TEXELS: u32 = 32;

/// An image seen from afar.
pub(super) struct Colours {
    size: UVec2,
    /// Linear, alpha as it is.
    texels: Vec<Vec4>,
}

impl Colours {
    pub(super) fn of(image: &Image) -> Self {
        let from = UVec2::new(image.width, image.height).max(UVec2::ONE);
        let size = from.min(UVec2::splat(TEXELS));
        let mut sums = vec![(Vec4::ZERO, 0.0f32); (size.x * size.y) as usize];
        let linear: [f32; 256] = std::array::from_fn(|byte| {
            let s = byte as f32 / 255.0;
            if s <= 0.040_45 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        });
        for (i, texel) in image.rgba.chunks_exact(4).enumerate() {
            let at = UVec2::new(i as u32 % from.x, i as u32 / from.x) * size / from;
            let (sum, count) = &mut sums[(at.y * size.x + at.x) as usize];
            *sum += Vec4::new(
                linear[usize::from(texel[0])],
                linear[usize::from(texel[1])],
                linear[usize::from(texel[2])],
                f32::from(texel[3]) / 255.0,
            );
            *count += 1.0;
        }
        let texels = sums.iter().map(|(sum, n)| *sum / n.max(1.0)).collect();
        Self { size, texels }
    }

    pub(super) fn at(&self, uv: Vec2) -> Vec4 {
        let size = self.size.as_vec2();
        let at = ((uv - uv.floor()) * size)
            .as_uvec2()
            .min(self.size - UVec2::ONE);
        self.texels[(at.y * self.size.x + at.x) as usize]
    }
}

struct Corner {
    at: [Vec3; 3],
    uv: [Vec2; 3],
    pane: usize,
}

pub(crate) struct Panes {
    mesh: TriMesh,
    corners: Vec<Corner>,
    materials: Vec<(Material, Option<Colours>)>,
}

impl Panes {
    pub(crate) fn new(panes: &[Pane]) -> Option<Self> {
        let mut positions = Vec::new();
        let mut triangles = Vec::new();
        let mut corners = Vec::new();
        for (index, pane) in panes.iter().enumerate() {
            let first = positions.len() as u32;
            positions.extend(
                pane.vertices
                    .iter()
                    .map(|vertex| pane.model.transform_point3(Vec3::from(vertex.position))),
            );
            for tri in pane.indices.chunks_exact(3) {
                let ids = [tri[0], tri[1], tri[2]];
                triangles.push(ids.map(|i| first + i));
                corners.push(Corner {
                    at: ids.map(|i| positions[(first + i) as usize]),
                    uv: ids.map(|i| Vec2::from(pane.vertices[i as usize].uv)),
                    pane: index,
                });
            }
        }
        (!triangles.is_empty()).then(|| Self {
            mesh: TriMesh::new(positions, triangles),
            corners,
            materials: panes
                .iter()
                .map(|pane| (pane.material, pane.image.as_ref().map(Colours::of)))
                .collect(),
        })
    }

    pub(crate) fn triangles(&self) -> impl Iterator<Item = [Vec3; 3]> + '_ {
        self.corners.iter().map(|corner| corner.at)
    }

    /// What the glass on `ray`'s way leaves of light, over its first `far`
    /// metres.
    pub(crate) fn through(&self, mut ray: Ray, mut far: f32) -> Vec3 {
        /// Past this many faces what is left says nothing.
        const MOST: usize = 16;
        const STEP_M: f32 = 1e-3;
        let mut light = Vec3::ONE;
        for _ in 0..MOST {
            let Some(hit) = self.mesh.raycast(ray).filter(|hit| hit.t < far) else {
                break;
            };
            let corner = &self.corners[hit.tri as usize];
            let (material, colours) = &self.materials[corner.pane];
            let texel = colours
                .as_ref()
                .map_or(Vec4::ONE, |colours| colours.at(corner.uv_at(hit.point)));
            light *= material.through(texel);
            ray.origin = hit.point + ray.dir * STEP_M;
            far -= hit.t + STEP_M;
        }
        light
    }
}

impl Corner {
    fn uv_at(&self, point: Vec3) -> Vec2 {
        let [a, b, c] = self.at;
        let across = (b - a).cross(c - a);
        let whole = across.length_squared().max(1e-20);
        let v = (point - a).cross(c - a).dot(across) / whole;
        let w = (b - a).cross(point - a).dot(across) / whole;
        self.uv[0] + (self.uv[1] - self.uv[0]) * v + (self.uv[2] - self.uv[0]) * w
    }
}
