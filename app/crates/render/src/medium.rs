use crate::frame::Frame;
use bytemuck::{Pod, Zeroable};
use luma_scene::environment::HazeAppearance;

/// Outdoor haze falls by e every fifty metres of altitude, without an XY edge.
const OUTDOOR_SCALE_HEIGHT_M: f32 = 50.0;
/// How far out from a projector outdoor haze is lit for its beams' glow: a
/// fixture cone's reach. The glow grid has a fixed number of cells, so the
/// full range a beam is drawn to would make every cell coarse.
const LASER_REACH_M: f32 = 30.0;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(crate) struct Uniform {
    pub shape: [f32; 4],
    pub wind: [f32; 4],
    pub min: [f32; 4],
    pub max: [f32; 4],
    /// The simulated haze's grid (`haze_sim.rs`): xyz its low corner, w 1
    /// where there is one, 0 where all the haze is procedural.
    pub sim_min: [f32; 4],
    /// xyz the grid's high corner, w how far inside it a read stays.
    pub sim_max: [f32; 4],
}
impl Uniform {
    pub fn new(
        frame: &Frame,
        sigma: f32,
        time: f32,
        sim: Option<crate::haze_sim::Reading>,
    ) -> Self {
        let HazeAppearance {
            cloudiness,
            cloud_size,
            turbulence,
            wind_speed,
            wind_direction,
            ..
        } = frame.haze_appearance.sanitized();
        // Low quality lights uniform haze: its beams are closed-form, and
        // a surface or the sky behind takes the same haze, without clouds.
        let cloudiness = if crate::quality::QualityBudget::of(frame.quality).marched {
            cloudiness
        } else {
            0.0
        };
        let angle = wind_direction.to_radians();
        // The density field outdoors is global; a rig's dimensions must never
        // cut a hole in it, so there the bounds only say where haze is lit.
        let (bounds, scale_height) = if frame.sky.is_some() {
            (
                outdoor_lit_bounds(&frame.fixture_cones, &frame.lasers),
                OUTDOOR_SCALE_HEIGHT_M,
            )
        } else {
            (frame.haze_bounds, 0.0)
        };
        Self {
            shape: [cloudiness, cloud_size, turbulence, 16.0],
            wind: [
                wind_speed * angle.cos(),
                wind_speed * angle.sin(),
                if frame.sky.is_none() && frame.walls.is_some() {
                    1.0
                } else {
                    0.0
                },
                time,
            ],
            min: bounds.min.extend(sigma).to_array(),
            max: bounds.max.extend(scale_height).to_array(),
            sim_min: sim.map_or([0.0; 4], |s| s.lo.extend(1.0).to_array()),
            sim_max: sim.map_or([0.0; 4], |s| s.hi.extend(s.inset).to_array()),
        }
    }
}
/// What [`outdoor_lit_bounds`] rounds outwards to, metres. A cone reaches 24
/// to 60 m, so this adds a tenth to the bounds, and a show's lit sets land on
/// a handful of them: on the main stage a track's drop rebuilt the glow's
/// occupancy nine times a second at exact bounds and once in two seconds
/// at these.
const LIT_BOUNDS_STEP_M: f32 = 8.0;

/// Where outdoor haze is lit: as far as each fixture cone reaches, and
/// [`LASER_REACH_M`] out through each projector's scan, rounded outwards to
/// whole [`LIT_BOUNDS_STEP_M`]. The fixtures' haze lighting and the haze glow
/// are scheduled over it, so light that leaves it scatters nowhere.
///
/// Rounded because everything laid over the bounds is built again when they
/// move, the glow's occupancy on the CPU in tens of milliseconds, and they
/// move with every light that comes on or goes off at the rig's edge.
fn outdoor_lit_bounds(
    cones: &[crate::frame::FixtureCone],
    lasers: &[crate::laser::LaserScan],
) -> luma_scene::Aabb {
    let cones = cones.iter().flat_map(|light| {
        let radius = glam::Vec3::splat(light.range);
        [light.position - radius, light.position + radius]
    });
    // A scan's corners and middle at the reach, and where it leaves.
    let lasers = lasers.iter().flat_map(|scan| {
        let reach = [
            (-1.0, -1.0),
            (1.0, -1.0),
            (-1.0, 1.0),
            (1.0, 1.0),
            (0.0, 0.0),
        ]
        .map(|(x, y)| scan.origin + scan.direction(x, y) * LASER_REACH_M);
        std::iter::once(scan.origin).chain(reach)
    });
    let bounds = luma_scene::Aabb::from_points(cones.chain(lasers));
    if bounds.is_empty() {
        luma_scene::Aabb::new(glam::Vec3::ZERO, glam::Vec3::ZERO)
    } else {
        luma_scene::Aabb::new(
            (bounds.min / LIT_BOUNDS_STEP_M).floor() * LIT_BOUNDS_STEP_M,
            (bounds.max / LIT_BOUNDS_STEP_M).ceil() * LIT_BOUNDS_STEP_M,
        )
    }
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(crate) struct CacheUniform {
    pub medium: Uniform,
    pub count: [u32; 4],
}

pub(crate) struct Cache {
    pub view: wgpu::TextureView,
    capacity: usize,
}
impl Cache {
    pub fn new(device: &wgpu::Device) -> Self {
        Self {
            view: Self::allocate(device, 1),
            capacity: 1,
        }
    }
    fn allocate(device: &wgpu::Device, capacity: usize) -> wgpu::TextureView {
        device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("haze-optical-depth-cache"),
                size: wgpu::Extent3d {
                    width: 16 * 16,
                    height: 16 * (capacity as u32).div_ceil(16),
                    depth_or_array_layers: 33,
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
    pub fn ensure(&mut self, device: &wgpu::Device, count: usize) {
        if count > self.capacity {
            self.capacity = count.next_power_of_two();
            self.view = Self::allocate(device, self.capacity);
        }
    }
}

#[cfg(test)]
mod tests;
