//! A face of cells' light in the haze, baked every frame into a brick of
//! voxels that the haze's march reads in place of `panel_scatter`.
//!
//! What a ray picks up from a face of cells at a point is the face's light
//! there (`panel.wgsl`) times the haze's phase toward the camera, and on one
//! frame every ray leaves the same camera: the light the haze at a point
//! sends the camera, per unit of haze, depends on the point alone. So it is
//! taken once per voxel of a brick laid along the face (`panel_volume.wgsl`)
//! and the march reads it back between voxels, times the haze it walks
//! through at its own nodes. The haze's wisps stay as fine as the march
//! samples them; only the face's light is the brick's.
//!
//! A brick is a frustum in front of the face: across it, the face's half
//! extent widened by the field's spread at each distance, so the cells near
//! the face are a few voxels each; along it, distances that grow away from
//! the face, as far as the march carries the face's light before the shared
//! grid takes it (`fog_grid.rs`). Its light already holds the range's taper
//! and the grid's share.
//!
//! Nothing is kept from one frame to the next: every brick handed out is
//! baked again from this frame's cells and camera before the haze reads it,
//! and a face given no brick is read through `panel_scatter` as before.

use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Vec3};

use crate::light_index::{LightCore, LightRest};

/// Voxels along a brick's right, up and depth.
pub(crate) const BRICK: [u32; 3] = [32, 32, 32];
/// Bricks along a row of the atlas.
const COLUMNS: u32 = 16;
/// Bytes of one brick: half-float RGBA voxels, 256 KiB at 32³.
const BRICK_BYTES: usize = (BRICK[0] * BRICK[1] * BRICK[2]) as usize * 8;
/// The most the bricks may take, 32 MiB: 128 faces at once. Past it the
/// nearest faces take the bricks.
pub(crate) const BUDGET_BYTES: usize = 32 << 20;
pub(crate) const MAX_BRICKS: usize = BUDGET_BYTES / BRICK_BYTES;
/// How much wider than the field's own spread a brick opens: far off, a
/// quarter of the cells is one cone widened by its spread (`panel_cone`),
/// up to an eighth wider than the field.
const WIDEN: f32 = 1.25;
/// The depth, as a share of the brick's, below which its slices are even:
/// past it each slice is as many times deeper than the last.
const NEAR_SHARE: f32 = 0.02;

/// One face's brick for the bake: where its cone is and how far its light
/// reaches, the cone's beam, and where the face's cells are in `panel_data`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable, PartialEq)]
pub(crate) struct Brick {
    pub position: [f32; 3],
    /// How far in front of the face the brick reaches, metres.
    pub depth: f32,
    pub direction: [f32; 3],
    /// Where the face starts in `panel_data`.
    pub panel: f32,
    pub cos_beam: f32,
    pub cos_field: f32,
    pub range: f32,
    pub handover: f32,
    /// The tangent of the field's half angle.
    pub tangent: f32,
    /// Its index in the atlas.
    pub slot: f32,
    pub pad: [f32; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(crate) struct Uniform {
    /// xyz: the camera, w: the white leak (`panel_tint`).
    pub camera: [f32; 4],
}

/// How far in front of its face the march carries a cone's light: its range,
/// or where the shared grid has taken all of it (`beam_span`).
fn depth(core: &LightCore, rest: &LightRest) -> f32 {
    core.range
        .min(rest.handover * crate::fog_grid::HANDOVER_BAND)
        .max(1e-3)
}

/// The bricks for this frame's cones: one for each face whose light can be
/// seen, nearest the eye first, at most [`MAX_BRICKS`]. `cores` and `rests`
/// are the cones as the haze reads them; a face's start in `panel_data` is
/// its rest's `panel`. Each brick's `slot` is its place in the list.
pub(crate) fn bricks(
    cores: &[LightCore],
    rests: &[LightRest],
    view_proj: Mat4,
    eye: Vec3,
) -> Vec<Brick> {
    // The four sides of the view: together they keep only what is in front
    // of the eye, and a light's reach is a ball about its lens.
    let rows = [view_proj.row(0), view_proj.row(1), view_proj.row(3)];
    let sides = [
        rows[2] + rows[0],
        rows[2] - rows[0],
        rows[2] + rows[1],
        rows[2] - rows[1],
    ]
    .map(|plane| plane / plane.truncate().length().max(1e-12));
    let mut seen: Vec<(f32, Brick)> = cores
        .iter()
        .zip(rests)
        .filter(|(_, rest)| rest.panel > 0.5 && rest.haze_gain > 0.0)
        .filter_map(|(core, rest)| {
            let centre = Vec3::from(core.position);
            let depth = depth(core, rest);
            let inside = sides
                .iter()
                .all(|plane| plane.dot(centre.extend(1.0)) >= -depth);
            inside.then(|| {
                (
                    centre.distance_squared(eye),
                    Brick {
                        position: core.position,
                        depth,
                        direction: rest.direction,
                        panel: rest.panel,
                        cos_beam: rest.cos_beam,
                        cos_field: rest.cos_field,
                        range: core.range,
                        handover: rest.handover,
                        tangent: rest.field_tangent,
                        slot: 0.0,
                        pad: [0.0; 2],
                    },
                )
            })
        })
        .collect();
    seen.sort_by(|a, b| a.0.total_cmp(&b.0));
    seen.into_iter()
        .take(MAX_BRICKS)
        .enumerate()
        .map(|(slot, (_, brick))| Brick {
            slot: slot as f32,
            ..brick
        })
        .collect()
}

/// Tells each face that has a brick where it is: the second word of the
/// face's parts count (`panel.wgsl`'s `PANEL_HEAD - 1`), which
/// [`crate::panel::pack`] leaves at minus one.
pub(crate) fn mark(words: &mut [[f32; 4]], bricks: &[Brick]) {
    for brick in bricks {
        words[brick.panel as usize + crate::panel::HEAD - 1][1] = brick.slot;
    }
}

/// The constants the bake and the march share.
pub(crate) fn prelude() -> String {
    format!(
        "const PANEL_BRICK: vec3<f32> = vec3<f32>({:?}, {:?}, {:?});\n\
         const PANEL_BRICK_COLUMNS: u32 = {COLUMNS}u;\n\
         const PANEL_NEAR_SHARE: f32 = {NEAR_SHARE:?};\n\
         const PANEL_WIDEN: f32 = {WIDEN:?};\n{}",
        BRICK[0] as f32,
        BRICK[1] as f32,
        BRICK[2] as f32,
        include_str!("shaders/panel_volume_map.wgsl"),
    )
}

/// The bricks' atlas: [`COLUMNS`] bricks a row, as many rows as the most
/// bricks any frame has needed so far.
pub(crate) struct Atlas {
    pub view: wgpu::TextureView,
    capacity: usize,
}

impl Atlas {
    pub fn new(device: &wgpu::Device) -> Self {
        Self {
            view: Self::allocate(device, 1),
            capacity: 1,
        }
    }

    fn allocate(device: &wgpu::Device, capacity: usize) -> wgpu::TextureView {
        let columns = (capacity as u32).min(COLUMNS);
        let rows = (capacity as u32).div_ceil(COLUMNS);
        device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("panel-volume"),
                size: wgpu::Extent3d {
                    width: BRICK[0] * columns,
                    height: BRICK[1] * rows,
                    depth_or_array_layers: BRICK[2],
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D3,
                format: wgpu::TextureFormat::Rgba16Float,
                usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
            .create_view(&wgpu::TextureViewDescriptor::default())
    }

    /// Room for `count` bricks, grown a row at a time.
    pub fn ensure(&mut self, device: &wgpu::Device, count: usize) {
        if count > self.capacity {
            self.capacity = if count <= COLUMNS as usize {
                COLUMNS as usize
            } else {
                count.next_multiple_of(COLUMNS as usize)
            };
            self.view = Self::allocate(device, self.capacity);
        }
    }

    /// Bytes the atlas holds.
    #[cfg(test)]
    pub fn bytes(&self) -> usize {
        self.capacity * BRICK_BYTES
    }
}

/// Workgroups of the bake for `count` bricks: 4×4×4 voxels each.
pub(crate) fn dispatch(count: usize) -> [u32; 3] {
    [BRICK[0] / 4, BRICK[1] / 4, BRICK[2] / 4 * count as u32]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cone(at: Vec3, panel: f32) -> (LightCore, LightRest) {
        let core = LightCore {
            position: at.to_array(),
            range: 10.0,
        };
        let rest = LightRest {
            direction: [0.0, 0.0, -1.0],
            cos_beam: 0.95,
            color: [1.0; 3],
            intensity: 1.0,
            cos_field: 0.9,
            handover: 2.0,
            gobo: 0.0,
            gobo_rotation: 0.0,
            shadow_slot: -1.0,
            haze_gain: 1.0,
            inverse_right_length: 1.0,
            field_tangent: 0.48,
            lens_distance: 0.0,
            panel,
            lens_reserved: [0.0; 2],
        };
        (core, rest)
    }

    /// Looking down +Y from the origin, 90 degrees wide.
    fn view() -> Mat4 {
        Mat4::perspective_infinite_reverse_rh(std::f32::consts::FRAC_PI_2, 1.0, 0.1)
            * Mat4::look_at_rh(Vec3::ZERO, Vec3::Y, Vec3::Z)
    }

    #[test]
    fn bricks_go_to_the_faces_in_view_nearest_first_up_to_the_cap() {
        let lights = [
            cone(Vec3::new(0.0, 9.0, 0.0), 40.0),
            // Behind the eye, and far beside the view: no light of theirs
            // can be seen.
            cone(Vec3::new(0.0, -9.0, 0.0), 80.0),
            cone(Vec3::new(30.0, 5.0, 0.0), 120.0),
            // A plain cone has no face to bake.
            cone(Vec3::new(0.0, 2.0, 0.0), 0.0),
            // Beside the view, but its light reaches into it.
            cone(Vec3::new(6.0, 3.0, 0.0), 160.0),
        ];
        let (cores, rests): (Vec<_>, Vec<_>) = lights.into_iter().unzip();
        let seen = bricks(&cores, &rests, view(), Vec3::ZERO);
        let faces: Vec<_> = seen.iter().map(|brick| brick.panel).collect();
        assert_eq!(faces, [160.0, 40.0]);
        assert_eq!(seen.iter().map(|b| b.slot).collect::<Vec<_>>(), [0.0, 1.0]);
        // A crowd of faces in view fills the bricks there are, nearest first.
        let crowd: Vec<_> = (0..MAX_BRICKS + 9)
            .map(|i| cone(Vec3::new(0.0, 3.0 + i as f32, 0.0), 40.0 + i as f32))
            .collect();
        let (cores, rests): (Vec<_>, Vec<_>) = crowd.into_iter().unzip();
        let seen = bricks(&cores, &rests, view(), Vec3::ZERO);
        assert_eq!(seen.len(), MAX_BRICKS);
        assert!(seen.windows(2).all(|pair| pair[0].panel < pair[1].panel));
    }

    #[test]
    fn the_atlas_grows_as_faces_need_it_within_its_budget() {
        let gpu = crate::gpu::Gpu::shared().unwrap();
        let device = gpu.device();
        let mut atlas = Atlas::new(device);
        atlas.ensure(device, 3);
        let few = atlas.bytes();
        assert!(few >= 3 * BRICK_BYTES && few < BUDGET_BYTES);
        atlas.ensure(device, MAX_BRICKS);
        assert!(atlas.bytes() >= MAX_BRICKS * BRICK_BYTES && atlas.bytes() <= BUDGET_BYTES);
    }
}
