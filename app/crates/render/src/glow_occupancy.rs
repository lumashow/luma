//! What blocks the haze's glow (`haze_glow.rs`): the stage's geometry in
//! the glow's grid, as the share of straight lines along each axis that it
//! stops in each cell.
//!
//! A cell is cut into [`SUB`]³ sub-cells, and every opaque surface but the
//! fixtures' marks the sub-cells it passes through. Along x, a cell blocks
//! the share of its [`SUB`]² lines along x that cross a marked sub-cell: a
//! wall across x blocks all of them, a deck lying along x none. A coarser
//! level joins each pair of cells along an axis, a line stopped by either,
//! and averages the pairs beside each other, so a thin wall still blocks
//! all of a coarse cell's lines across it.
//!
//! Built on the CPU, only when the geometry or the grid changes, like the
//! fixtures' shadow maps. A show moves the grid between a few places, as
//! groups of lights come on and go off, so the last few grids are kept.

use std::hash::{Hash, Hasher};

use glam::{UVec3, Vec3};

use crate::frame::Frame;

const SUB: u32 = 4;
/// The format: the share blocked along x, y and z; alpha unused.
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

pub(crate) struct Occupancy {
    built: Recent<Built>,
    nothing: Built,
}

struct Built {
    view: wgpu::TextureView,
    solid: Solid,
}

/// How many grids [`Occupancy`] keeps. Each holds its marks, a byte a
/// sub-cell: 8 MB at the high quality's grid.
const KEPT: usize = 4;

/// The last few values built, each under the key it was built from, the one
/// in use first.
struct Recent<T> {
    entries: Vec<(u64, T)>,
}

impl<T> Recent<T> {
    fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    fn put_in_use(&mut self, key: u64, build: impl FnOnce() -> T) {
        if let Some(at) = self.entries.iter().position(|(kept, _)| *kept == key) {
            self.entries[..=at].rotate_right(1);
        } else {
            self.entries.insert(0, (key, build()));
            self.entries.truncate(KEPT);
        }
    }

    fn in_use(&self) -> Option<&T> {
        self.entries.first().map(|(_, value)| value)
    }
}

pub(crate) struct Solid {
    dims: UVec3,
    min: Vec3,
    /// A sub-cell's size, metres.
    sub: Vec3,
    /// One per sub-cell, x fastest: whether a surface passes through it.
    marks: Vec<bool>,
    /// One per cell, x fastest: whether any of its sub-cells is marked. Most
    /// of a grid is air, and a cell of air has nothing to count.
    touched: Vec<bool>,
}

impl Occupancy {
    pub(crate) fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        let (_, view) = upload(device, queue, &[vec![[0; 4]]], [1, 1, 1]);
        Self {
            built: Recent::new(),
            nothing: Built {
                view,
                solid: Solid::empty(),
            },
        }
    }

    fn in_use(&self) -> &Built {
        self.built.in_use().unwrap_or(&self.nothing)
    }

    pub(crate) fn view(&self) -> &wgpu::TextureView {
        &self.in_use().view
    }

    pub(crate) fn solid(&self) -> &Solid {
        &self.in_use().solid
    }

    pub(crate) fn update(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        frame: &Frame,
        (min, max): (Vec3, Vec3),
        size: [u32; 3],
        levels: u32,
    ) {
        let casters = || {
            frame
                .draws
                .iter()
                .take(frame.draws.len() - frame.transparent.len())
                .filter(|d| !crate::frame::is_luminaire(frame, d))
        };
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        size.hash(&mut hash);
        for v in min.to_array().into_iter().chain(max.to_array()) {
            v.to_bits().hash(&mut hash);
        }
        for draw in casters() {
            frame.meshes[draw.mesh].key.hash(&mut hash);
            for v in draw.model.to_cols_array() {
                v.to_bits().hash(&mut hash);
            }
        }
        self.built.put_in_use(hash.finish(), || {
            profiling::scope!("glow occupancy");
            let mut solid = Solid::over((min, max), size);
            for draw in casters() {
                solid.mark_mesh(&frame.meshes[draw.mesh], &draw.model);
            }
            let view = levels_view(device, queue, &solid, size, levels);
            Built { view, solid }
        });
    }
}

fn levels_view(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    solid: &Solid,
    size: [u32; 3],
    levels: u32,
) -> wgpu::TextureView {
    let mut level = solid.blocking(size);
    let mut sizes = vec![size];
    let mut chain = Vec::new();
    for _ in 1..levels {
        let finer = *sizes.last().unwrap_or(&size);
        let coarser = finer.map(|n| (n / 2).max(1));
        let next = join(&level, finer, coarser);
        chain.push(std::mem::replace(&mut level, next));
        sizes.push(coarser);
    }
    chain.push(level);
    let texels: Vec<Vec<[u8; 4]>> = chain
        .iter()
        .map(|level| {
            level
                .iter()
                .map(|b| {
                    let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
                    [byte(b[0]), byte(b[1]), byte(b[2]), 0]
                })
                .collect()
        })
        .collect();
    upload(device, queue, &texels, size).1
}

impl Solid {
    pub(crate) fn empty() -> Self {
        Self::over((Vec3::ZERO, Vec3::ONE), [0; 3])
    }

    /// Nothing yet, between the two corners, in `size` cells.
    pub(crate) fn over((min, max): (Vec3, Vec3), size: [u32; 3]) -> Self {
        let dims = UVec3::from_array(size) * SUB;
        Self {
            dims,
            min,
            sub: (max - min) / dims.max(UVec3::ONE).as_vec3(),
            marks: vec![false; dims.element_product() as usize],
            touched: vec![false; size.iter().product::<u32>() as usize],
        }
    }

    pub(crate) fn mark_mesh(&mut self, mesh: &luma_scene::mesh::MeshData, model: &glam::Mat4) {
        for ids in mesh.indices.chunks_exact(3) {
            let corner = |i: usize| {
                model.transform_point3(Vec3::from_array(mesh.vertices[ids[i] as usize].position))
            };
            self.mark([corner(0), corner(1), corner(2)]);
        }
    }

    fn set(&mut self, at: UVec3) {
        let index = at.x + self.dims.x * (at.y + self.dims.y * at.z);
        self.marks[index as usize] = true;
        let (cell, cells) = (at / SUB, self.dims / SUB);
        self.touched[(cell.x + cells.x * (cell.y + cells.y * cell.z)) as usize] = true;
    }

    /// Seen down the axis it
    /// faces most, each column of sub-cells it overlaps takes the depths
    /// its plane spans across the column, so the work is its area in
    /// sub-cells, clipped to the grid, however large it is.
    pub(crate) fn mark(&mut self, [a, b, c]: [Vec3; 3]) {
        if ![a, b, c].iter().all(|p| p.is_finite()) {
            return;
        }
        let normal = (b - a).cross(c - a);
        let facing = normal.abs();
        let down = if facing.x >= facing.y && facing.x >= facing.z {
            0
        } else if facing.y >= facing.z {
            1
        } else {
            2
        };
        let (u, v) = ((down + 1) % 3, (down + 2) % 3);
        if facing[down] <= 0.0 {
            return;
        }
        // In sub-cells from the grid's corner.
        let cell = |p: Vec3| (p - self.min) / self.sub;
        let [a, b, c] = [cell(a), cell(b), cell(c)];
        let dims = self.dims.as_vec3();
        // Most of a detailed mesh's triangles are smaller than a sub-cell.
        // One that lies in a single sub-cell marks it, or nothing outside
        // the grid.
        let inside = a.floor();
        if inside == b.floor() && inside == c.floor() {
            if inside.cmpge(Vec3::ZERO).all() && inside.cmplt(dims).all() {
                self.set(inside.as_uvec3());
            }
            return;
        }
        let normal = (b - a).cross(c - a);
        let span = |axis: usize| {
            let low = a[axis].min(b[axis]).min(c[axis]).floor().max(0.0);
            let high = a[axis]
                .max(b[axis])
                .max(c[axis])
                .floor()
                .min(dims[axis] - 1.0);
            (low as i64, high as i64)
        };
        let ((u0, u1), (v0, v1)) = (span(u), span(v));
        let (deepest, shallowest) = (
            a[down].min(b[down]).min(c[down]),
            a[down].max(b[down]).max(c[down]),
        );
        // Each edge as a half-plane in (u, v), pushed out by half a cell's
        // reach across it, so a column the triangle only clips still counts.
        let sense = normal[down].signum();
        let edges = [(a, b), (b, c), (c, a)].map(|(p, q)| {
            let (du, dv) = (q[u] - p[u], q[v] - p[v]);
            let (nu, nv) = (-dv * sense, du * sense);
            (nu, nv, nu * p[u] + nv * p[v], 0.5 * (nu.abs() + nv.abs()))
        });
        let tilt = 0.5 * (normal[u].abs() + normal[v].abs()) / normal[down].abs();
        let mut at = UVec3::ZERO;
        for i in u0..=u1 {
            for j in v0..=v1 {
                let (pu, pv) = (i as f32 + 0.5, j as f32 + 0.5);
                if edges
                    .iter()
                    .any(|&(nu, nv, d, reach)| nu * pu + nv * pv - d < -reach)
                {
                    continue;
                }
                let depth =
                    a[down] - (normal[u] * (pu - a[u]) + normal[v] * (pv - a[v])) / normal[down];
                let low = (depth - tilt).max(deepest).floor().max(0.0);
                let high = (depth + tilt).min(shallowest).floor().min(dims[down] - 1.0);
                at[u] = i as u32;
                at[v] = j as u32;
                let mut k = low;
                while k <= high {
                    at[down] = k as u32;
                    self.set(at);
                    k += 1.0;
                }
            }
        }
    }

    fn sub_cell(&self, p: Vec3) -> Option<UVec3> {
        let at = ((p - self.min) / self.sub).floor();
        if at.cmplt(Vec3::ZERO).any() || at.cmpge(self.dims.as_vec3()).any() {
            return None;
        }
        Some(at.as_uvec3())
    }

    fn index(&self, p: Vec3) -> Option<usize> {
        let at = self.sub_cell(p)?;
        Some((at.x + self.dims.x * (at.y + self.dims.y * at.z)) as usize)
    }

    /// [`Self::openness`] of a grid with nothing in it.
    pub(crate) fn clear(size: [u32; 3]) -> Vec<[f32; 3]> {
        let cells = UVec3::from_array(size);
        (0..cells.element_product())
            .map(|i| {
                let at = [
                    i % cells.x,
                    (i / cells.x) % cells.y,
                    i / (cells.x * cells.y),
                ];
                at.map(|along| if along == 0 { 0.0 } else { 1.0 })
            })
            .collect()
    }

    /// How open the way from each cell's middle to the middles of the cells
    /// at −x, −y and −z is: the share of its [`SUB`]² straight lines that meet
    /// nothing. The grid's own low sides are closed.
    pub(crate) fn openness(&self, size: [u32; 3]) -> Vec<[f32; 3]> {
        const HALF: u32 = SUB / 2;
        let cells = UVec3::from_array(size);
        let index = |at: UVec3| (at.x + self.dims.x * (at.y + self.dims.y * at.z)) as usize;
        let touched = |c: UVec3| self.touched[(c.x + cells.x * (c.y + cells.y * c.z)) as usize];
        let mut out = Vec::with_capacity(cells.element_product() as usize);
        for i in 0..cells.element_product() {
            let c = UVec3::new(
                i % cells.x,
                (i / cells.x) % cells.y,
                i / (cells.x * cells.y),
            );
            out.push([0, 1, 2].map(|axis| {
                if c[axis] == 0 {
                    return 0.0;
                }
                let mut before = c;
                before[axis] -= 1;
                if !touched(c) && !touched(before) {
                    return 1.0;
                }
                let mut stopped = 0;
                for line in 0..SUB * SUB {
                    let mut at = c * SUB;
                    at[(axis + 1) % 3] += line % SUB;
                    at[(axis + 2) % 3] += line / SUB;
                    let first = at[axis] - HALF;
                    stopped += u32::from((first..first + SUB).any(|k| {
                        at[axis] = k;
                        self.marks[index(at)]
                    }));
                }
                1.0 - stopped as f32 / (SUB * SUB) as f32
            }));
        }
        out
    }

    fn blocking(&self, size: [u32; 3]) -> Vec<[f32; 3]> {
        let [nx, ny, nz] = size;
        let mut out = Vec::with_capacity((nx * ny * nz) as usize);
        for z in 0..nz {
            for y in 0..ny {
                for x in 0..nx {
                    if !self.touched[(x + nx * (y + ny * z)) as usize] {
                        out.push([0.0; 3]);
                        continue;
                    }
                    // The lines each axis's marked sub-cells stop, one bit
                    // per line across the other two.
                    let mut stopped = [0u16; 3];
                    for k in 0..SUB {
                        for j in 0..SUB {
                            for i in 0..SUB {
                                let at = UVec3::new(x, y, z) * SUB + UVec3::new(i, j, k);
                                let index = at.x + self.dims.x * (at.y + self.dims.y * at.z);
                                if self.marks[index as usize] {
                                    stopped[0] |= 1 << (j + SUB * k);
                                    stopped[1] |= 1 << (i + SUB * k);
                                    stopped[2] |= 1 << (i + SUB * j);
                                }
                            }
                        }
                    }
                    out.push(stopped.map(|lines| lines.count_ones() as f32 / (SUB * SUB) as f32));
                }
            }
        }
        out
    }

    /// A projector that sits on or in
    /// something is not stopped by it: only a surface after the beam is
    /// clear counts.
    pub(crate) fn reach(&self, origin: Vec3, direction: Vec3, range: f32) -> f32 {
        if self.marks.is_empty() {
            return range;
        }
        let step = 0.5 * self.sub.min_element();
        let mut clear = false;
        let mut travelled = 0.0;
        while travelled < range {
            let solid = self
                .index(origin + direction * travelled)
                .is_some_and(|i| self.marks[i]);
            if solid && clear {
                return travelled;
            }
            clear |= !solid;
            travelled += step;
        }
        range
    }
}

fn join(finer: &[[f32; 3]], size: [u32; 3], coarser: [u32; 3]) -> Vec<[f32; 3]> {
    let at = |x: u32, y: u32, z: u32| {
        let [x, y, z] = [x.min(size[0] - 1), y.min(size[1] - 1), z.min(size[2] - 1)];
        finer[(x + size[0] * (y + size[1] * z)) as usize]
    };
    let mut out = Vec::with_capacity(coarser.iter().product::<u32>() as usize);
    for z in 0..coarser[2] {
        for y in 0..coarser[1] {
            for x in 0..coarser[0] {
                let mut blocked = [0.0; 3];
                for axis in 0..3 {
                    for side in 0..4u32 {
                        let mut pair = [1.0f32; 2];
                        for (along, through) in pair.iter_mut().enumerate() {
                            let mut child = [2 * x, 2 * y, 2 * z];
                            child[axis] += along as u32;
                            child[(axis + 1) % 3] += side & 1;
                            child[(axis + 2) % 3] += side >> 1;
                            *through = 1.0 - at(child[0], child[1], child[2])[axis];
                        }
                        blocked[axis] += 0.25 * (1.0 - pair[0] * pair[1]);
                    }
                }
                out.push(blocked);
            }
        }
    }
    out
}

fn upload(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    levels: &[Vec<[u8; 4]>],
    size: [u32; 3],
) -> (wgpu::Texture, wgpu::TextureView) {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("glow-occupancy"),
        size: wgpu::Extent3d {
            width: size[0],
            height: size[1],
            depth_or_array_layers: size[2],
        },
        mip_level_count: levels.len() as u32,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D3,
        format: FORMAT,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    for (level, texels) in levels.iter().enumerate() {
        let [w, h, d] = size.map(|n| (n >> level).max(1));
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: level as u32,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            bytemuck::cast_slice(texels),
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(4 * w),
                rows_per_image: Some(h),
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: d,
            },
        );
    }
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    (texture, view)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn walled() -> Solid {
        let mut solid = Solid::over((Vec3::ZERO, Vec3::splat(2.0)), [2; 3]);
        for k in 0..2 * SUB {
            for j in 0..2 * SUB {
                let at = Vec3::new(0.4, j as f32, k as f32) * solid.sub + 0.5 * solid.sub;
                let at = solid.sub_cell(at).unwrap();
                solid.set(at);
            }
        }
        solid
    }

    #[test]
    fn triangles_mark_what_they_pass_through() {
        let mut solid = Solid::over((Vec3::ZERO, Vec3::splat(2.0)), [2; 3]);
        let corners = [
            Vec3::new(0.3, -1.0, -1.0),
            Vec3::new(0.4, 3.0, -1.0),
            Vec3::new(0.4, 3.0, 3.0),
            Vec3::new(0.3, -1.0, 3.0),
        ];
        solid.mark([corners[0], corners[1], corners[2]]);
        solid.mark([corners[0], corners[2], corners[3]]);
        let blocking = solid.blocking([2; 3]);
        for (i, cell) in blocking.iter().enumerate() {
            if i % 2 == 0 {
                assert_eq!(cell[0], 1.0, "{i}: {cell:?}");
            } else {
                assert_eq!(*cell, [0.0; 3], "{i}");
            }
        }
    }

    #[test]
    fn a_wall_blocks_the_lines_across_it() {
        let blocking = walled().blocking([2; 3]);
        assert_eq!(blocking[0][0], 1.0);
        assert!(
            blocking[0][1] < 0.5 && blocking[0][2] < 0.5,
            "{:?}",
            blocking[0]
        );
        assert_eq!(blocking[1], [0.0; 3], "the cell beside it is open");
    }

    #[test]
    fn a_coarse_cell_keeps_a_thin_wall() {
        let coarse = join(&walled().blocking([2; 3]), [2; 3], [1; 3]);
        assert_eq!(coarse[0][0], 1.0);
        assert!(coarse[0][1] < 0.5 && coarse[0][2] < 0.5, "{:?}", coarse[0]);
    }

    #[test]
    fn a_small_triangle_marks_its_sub_cell() {
        let mut solid = Solid::over((Vec3::ZERO, Vec3::splat(2.0)), [2; 3]);
        let at = Vec3::new(0.3, 0.3, 0.3);
        solid.mark([
            at,
            at + Vec3::new(0.02, 0.0, 0.01),
            at + Vec3::new(0.0, 0.02, 0.01),
        ]);
        assert!(solid.marks[solid.index(at).unwrap()]);
        assert_eq!(solid.marks.iter().filter(|mark| **mark).count(), 1);
        let blocking = solid.blocking([2; 3]);
        let line = 1.0 / (SUB * SUB) as f32;
        assert_eq!(blocking[0], [line; 3]);
        assert_eq!(blocking[1], [0.0; 3]);
        let outside = Vec3::splat(-1.0);
        solid.mark([
            outside,
            outside + Vec3::new(0.02, 0.0, 0.01),
            outside + Vec3::new(0.0, 0.02, 0.01),
        ]);
        assert_eq!(solid.marks.iter().filter(|mark| **mark).count(), 1);
    }

    #[test]
    fn a_grid_seen_lately_is_not_built_again() {
        let mut recent = Recent::new();
        let mut builds = 0;
        for key in [1, 2, 1, 2, 1] {
            recent.put_in_use(key, || {
                builds += 1;
                key
            });
            assert_eq!(recent.in_use(), Some(&key));
        }
        assert_eq!(builds, 2);
        for key in 3..3 + KEPT as u64 {
            recent.put_in_use(key, || key);
        }
        recent.put_in_use(1, || {
            builds += 1;
            1
        });
        assert_eq!(builds, 3);
    }

    #[test]
    fn a_beam_reaches_the_wall() {
        let solid = walled();
        let reach = solid.reach(Vec3::new(1.9, 0.5, 0.5), Vec3::NEG_X, 80.0);
        assert!((reach - 1.7).abs() < 0.15, "{reach}");
        let inside = solid.reach(Vec3::new(0.15, 0.5, 0.5), Vec3::X, 80.0);
        assert_eq!(inside, 80.0, "from inside the wall, out into the open");
        let along = solid.reach(Vec3::new(1.5, 0.5, 0.5), Vec3::Y, 80.0);
        assert_eq!(along, 80.0, "beside the wall, nothing in the way");
    }
}
