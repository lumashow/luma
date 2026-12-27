//! Indoors, at every quality that marches the haze, the haze is a fluid and
//! nothing else: the rig's heat lifts it, hazers puff it out and their jets
//! throw it, the house air turns the room over (supply low at the back,
//! extract in the roof), and slow drafts and the eddies the grid would
//! smear away (vorticity confinement) stir it. Haze settles out everywhere
//! over a few minutes. The house holds the room's mean at the Haze
//! control's: what the hazers do not make comes in with the supply air, and
//! what they make too much of goes out the extract, so the haze is uneven
//! the way the air leaves it, not pulled toward one level everywhere. The
//! renderer reads its density through `medium_density` (`medium.wgsl`), in
//! units of the room's mean.
//!
//! The venue's geometry stops the air (`haze_walls.rs`): haze goes round a
//! wall and out by a door. Where a building closes a room in, the house air
//! and the room's mean are that room's, and the air round it is the open
//! air's: clear in a venue with no sky, and under one the procedural field.
//! Open air with no building on it is the procedural field and nothing else:
//! a grid over a field is too coarse to show an eddy the field does not.
//!
//! The grids span the room from the floor up, 2 m past it: as many air
//! cells as the quality level spends (400 000 at High), each holding the
//! velocity on three faces and the temperature, and a haze grid twice as
//! fine. The cell is cubic and as small as that budget allows, so a bigger
//! room gets coarser air, not a grid that stops short.
//!
//! It steps at a fixed 30 Hz toward the frame's time, so the same times give
//! the same haze: a render that plays from the start and one that plays live
//! agree. A jump in time (a seek, a new scene) seeds the haze again from the
//! procedural clouds, layered like a room the hazers have worked for a
//! while, and runs a second of air over it before it is drawn.

use std::sync::mpsc::{self, Receiver, TryRecvError};

use bytemuck::{Pod, Zeroable};
use glam::{UVec3, Vec3};

use crate::frame::Frame;
use crate::haze_walls::{Input, Walls};

/// The binding the renderer's medium reads the haze at (`medium.wgsl`).
pub(crate) const BINDING: u32 = 30;
/// The coarsest level of the pressure solve fits one workgroup
/// (`solve_coarse`), so a grid holds at most 512 times this many air cells.
const COARSE_MAX: u32 = 1024;
/// Steps a second. The traces are unconditionally stable, and at this rate
/// the fastest air (a hazer's jet, 4.5 m/s) moves less than a cell a step.
const RATE: f32 = 30.0;
/// The most steps one frame catches up by; a slower frame rate lets the
/// haze fall behind the clock rather than stall the frame.
const CATCH_UP: u32 = 4;
/// A time jump this long or longer, or any back, starts the haze again: a
/// seek, which must leave no trace of where it came from.
const SEEK_S: f32 = 0.5;
/// What a fresh start runs before it is drawn: a second.
const WARM_UP_STEPS: u32 = 30;
const SLOTS: u32 = WARM_UP_STEPS + 4;
const SLOT_BYTES: u64 = 256;
/// Haze a hazer makes a second at full output, in mean units times cubic
/// metres: thin haze, not fog.
const HAZER_RATE: f32 = 18.0;
/// How far past the room the air is simulated. The haze's bounds reach 8 m
/// past it (`frame.rs`), where the medium fades the haze out; there a read
/// takes the grid's edge.
const ROOM_MARGIN_M: f32 = 2.0;
const BOUNDS_MARGIN_M: f32 = 8.0;
/// The seed's contrast: the procedural clouds' at the default cloudiness,
/// a start that looks like haze the air has been working.
const SEED_CONTRAST: f32 = 0.7;
const MAX_HAZERS: usize = 16;
const MAX_HEAT: usize = crate::frame::MAX_FIXTURE_CONES + 64;
/// A lit LED fixture turns its electrical power into heat at the head; it
/// puts out about 30 lm a watt drawn, so a 20 000 lm moving head is about
/// 0.65 kW of heat.
const LUMENS_PER_WATT: f32 = 30.0;
/// A laser projector's heat, watts.
const LASER_HEAT_W: f32 = 250.0;
/// The most heat one head puts out, watts: the biggest moving heads draw
/// about this. A cone brighter than any real one is no hotter.
const MAX_HEAT_W: f32 = 2000.0;
/// The turbulence the drafts and swirl are calibrated at: the default.
const STIRRING: f32 = 0.3;
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Step {
    air: [u32; 4],
    fine: [u32; 4],
    origin: [f32; 4],
    clock: [f32; 4],
    controls: [f32; 4],
    haze: [f32; 4],
    tiles: [u32; 4],
    room: [f32; 4],
    vents: [[f32; 4]; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Level {
    level: u32,
    color: u32,
    omega: f32,
    pad: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GpuHazer {
    at: [f32; 4],
    aim: [f32; 4],
    cycle: [f32; 4],
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct Grid {
    /// The domain's low corner, metres.
    pub lo: Vec3,
    /// The air cell, metres.
    pub cell: f32,
    /// Air cells per axis; a multiple of 8 on each.
    pub air: UVec3,
}

impl Grid {
    pub(crate) fn over(lo: Vec3, hi: Vec3, cells: f32) -> Option<Self> {
        let extent = hi - lo;
        if !(extent.min_element() > 0.5) || !extent.is_finite() {
            return None;
        }
        let mut cell = (extent.x * extent.y * extent.z / cells).cbrt();
        loop {
            let air = (extent / cell / 8.0).ceil().as_uvec3().max(UVec3::ONE) * 8;
            if air.x * air.y * air.z / 512 <= COARSE_MAX {
                return Some(Self { lo, cell, air });
            }
            cell *= 1.02;
        }
    }
    fn air_count(&self) -> u32 {
        self.air.x * self.air.y * self.air.z
    }
    pub(crate) fn fine(&self) -> UVec3 {
        self.air * 2
    }
    fn fine_count(&self) -> u32 {
        self.air_count() * 8
    }
    /// The domain's high corner: the grid rounds the bounds up.
    pub(crate) fn hi(&self) -> Vec3 {
        self.lo + self.air.as_vec3() * self.cell
    }
    fn tiles(&self) -> UVec3 {
        self.air / 8
    }
    fn levels(&self) -> u32 {
        (0..4).map(|l| self.air_count() >> (3 * l)).sum()
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Reading {
    pub lo: Vec3,
    pub hi: Vec3,
    /// Half a haze cell, metres: how far inside the grid a read stays.
    pub inset: f32,
}

pub(crate) struct Pipelines {
    shared: wgpu::BindGroupLayout,
    read: wgpu::BindGroupLayout,
    write: wgpu::BindGroupLayout,
    seed_air: wgpu::ComputePipeline,
    seed_haze: wgpu::ComputePipeline,
    pack_velocity: wgpu::ComputePipeline,
    advect_forward: wgpu::ComputePipeline,
    advect_correct: wgpu::ComputePipeline,
    curl: wgpu::ComputePipeline,
    confine: wgpu::ComputePipeline,
    forces: wgpu::ComputePipeline,
    divergence: wgpu::ComputePipeline,
    relax: wgpu::ComputePipeline,
    restrict: wgpu::ComputePipeline,
    prolong: wgpu::ComputePipeline,
    solve_coarse: wgpu::ComputePipeline,
    project: wgpu::ComputePipeline,
    haze_forward: wgpu::ComputePipeline,
    haze_correct: wgpu::ComputePipeline,
    haze_total: wgpu::ComputePipeline,
    pack_haze: wgpu::ComputePipeline,
    /// Every level, colour and over-relaxation a pass of the solve uses, a
    /// slot each ([`level_slot`]).
    levels: wgpu::Buffer,
    velocity_sampler: wgpu::Sampler,
    pub(crate) idle: wgpu::TextureView,
}

const OMEGAS: [f32; 2] = [1.15, 1.6];

fn level_slot(level: u32, color: u32, omega: usize) -> u32 {
    ((level * 2 + color) * 2 + omega as u32) * SLOT_BYTES as u32
}

fn entry(binding: u32, ty: wgpu::BindingType) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty,
        count: None,
    }
}

fn buffer(ty: wgpu::BufferBindingType, dynamic: bool) -> wgpu::BindingType {
    wgpu::BindingType::Buffer {
        ty,
        has_dynamic_offset: dynamic,
        min_binding_size: None,
    }
}

fn sampled() -> wgpu::BindingType {
    wgpu::BindingType::Texture {
        sample_type: wgpu::TextureSampleType::Float { filterable: true },
        view_dimension: wgpu::TextureViewDimension::D3,
        multisampled: false,
    }
}

fn written() -> wgpu::BindingType {
    wgpu::BindingType::StorageTexture {
        access: wgpu::StorageTextureAccess::WriteOnly,
        format: FORMAT,
        view_dimension: wgpu::TextureViewDimension::D3,
    }
}

pub(crate) fn layout_entry(visibility: wgpu::ShaderStages) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding: BINDING,
        visibility,
        ty: sampled(),
        count: None,
    }
}

impl Pipelines {
    pub(crate) fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        let storage = |read_only| buffer(wgpu::BufferBindingType::Storage { read_only }, false);
        let shared = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("haze-sim"),
            entries: &[
                entry(0, buffer(wgpu::BufferBindingType::Uniform, true)),
                entry(1, buffer(wgpu::BufferBindingType::Uniform, true)),
                entry(2, storage(false)),
                entry(3, storage(false)),
                entry(4, storage(true)),
                entry(5, storage(true)),
                entry(6, storage(true)),
                entry(7, storage(false)),
                entry(8, storage(false)),
                entry(9, storage(true)),
            ],
        });
        let read = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("haze-sim-read"),
            entries: &[
                entry(0, sampled()),
                entry(
                    1,
                    wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                ),
                entry(2, sampled()),
                entry(
                    3,
                    wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                ),
            ],
        });
        let write = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("haze-sim-write"),
            entries: &[entry(4, written()), entry(5, written())],
        });
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("haze-sim"),
            source: wgpu::ShaderSource::Wgsl(
                format!(
                    "{}{}",
                    crate::haze_field::prelude(),
                    include_str!("shaders/haze_sim.wgsl")
                )
                .into(),
            ),
        });
        let layout = |second: &wgpu::BindGroupLayout| {
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("haze-sim"),
                bind_group_layouts: &[Some(&shared), Some(second)],
                immediate_size: 0,
            })
        };
        let (reading, writing) = (layout(&read), layout(&write));
        let pipeline = |entry_point: &str, layout: &wgpu::PipelineLayout| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(entry_point),
                layout: Some(layout),
                module: &module,
                entry_point: Some(entry_point),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                cache: None,
            })
        };
        let levels = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("haze-sim-levels"),
            size: u64::from(level_slot(4, 0, 0)),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        for level in 0..4 {
            for color in 0..2 {
                for (o, &omega) in OMEGAS.iter().enumerate() {
                    queue.write_buffer(
                        &levels,
                        u64::from(level_slot(level, color, o)),
                        bytemuck::bytes_of(&Level {
                            level,
                            color,
                            omega,
                            pad: 0,
                        }),
                    );
                }
            }
        }
        let idle = device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("haze-sim-idle"),
                size: wgpu::Extent3d {
                    width: 1,
                    height: 1,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D3,
                format: FORMAT,
                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
            .create_view(&Default::default());
        Self {
            seed_air: pipeline("seed_air", &reading),
            seed_haze: pipeline("seed_haze", &reading),
            pack_velocity: pipeline("pack_velocity", &writing),
            advect_forward: pipeline("advect_forward", &reading),
            advect_correct: pipeline("advect_correct", &reading),
            curl: pipeline("curl", &reading),
            confine: pipeline("confine", &reading),
            forces: pipeline("forces", &reading),
            divergence: pipeline("divergence", &reading),
            relax: pipeline("relax", &reading),
            restrict: pipeline("restrict_residual", &reading),
            prolong: pipeline("prolong", &reading),
            solve_coarse: pipeline("solve_coarse", &reading),
            project: pipeline("project", &reading),
            haze_forward: pipeline("haze_forward", &reading),
            haze_correct: pipeline("haze_correct", &reading),
            haze_total: pipeline("haze_total", &reading),
            pack_haze: pipeline("pack_haze", &writing),
            shared,
            read,
            write,
            levels,
            velocity_sampler: device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("haze-sim-velocity"),
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                ..Default::default()
            }),
            idle,
        }
    }
}

struct State {
    grid: Grid,
    /// What `walls` was found from ([`obstacle_key`]), `None` for no walls
    /// yet.
    key: Option<u64>,
    walls: Walls,
    walls_buffer: wgpu::Buffer,
    steps: wgpu::Buffer,
    hazers: wgpu::Buffer,
    heat: wgpu::Buffer,
    tiles: wgpu::Buffer,
    field: wgpu::TextureView,
    shared: wgpu::BindGroup,
    read: wgpu::BindGroup,
    write: wgpu::BindGroup,
    time: f64,
    tick: u64,
    seeded: bool,
}

impl State {
    fn new(
        device: &wgpu::Device,
        pipelines: &Pipelines,
        grid: Grid,
        noise: &crate::haze_field::HazeField,
    ) -> Self {
        let storage = |label: &str, size: u64, usage: wgpu::BufferUsages| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size,
                usage: wgpu::BufferUsages::STORAGE | usage,
                mapped_at_creation: false,
            })
        };
        let air = storage(
            "haze-sim-air",
            u64::from(grid.air_count()) * 4 * 16,
            wgpu::BufferUsages::empty(),
        );
        let haze = storage(
            "haze-sim-haze",
            u64::from(grid.fine_count()) * 3 * 4,
            wgpu::BufferUsages::empty(),
        );
        let mg = storage(
            "haze-sim-pressure",
            u64::from(grid.levels()) * 8,
            wgpu::BufferUsages::empty(),
        );
        let totals = storage("haze-sim-totals", 8, wgpu::BufferUsages::empty());
        let walls_buffer = storage(
            "haze-sim-walls",
            u64::from(grid.levels()) * 4,
            wgpu::BufferUsages::COPY_DST,
        );
        let hazers = storage(
            "haze-sim-hazers",
            (MAX_HAZERS * std::mem::size_of::<GpuHazer>()) as u64,
            wgpu::BufferUsages::COPY_DST,
        );
        let heat = storage(
            "haze-sim-heat",
            (MAX_HEAT * 16) as u64,
            wgpu::BufferUsages::COPY_DST,
        );
        let tile_count = grid.tiles().x * grid.tiles().y * grid.tiles().z;
        // A source reaches at most two tiles along each axis: a tile is 8
        // cells, wider than any source's reach.
        let tiles = storage(
            "haze-sim-tiles",
            (u64::from(tile_count) + 1 + MAX_HEAT as u64 * 8) * 4,
            wgpu::BufferUsages::COPY_DST,
        );
        let steps = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("haze-sim-steps"),
            size: u64::from(SLOTS) * SLOT_BYTES,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let texture = |label: &str, size: UVec3| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d {
                    width: size.x,
                    height: size.y,
                    depth_or_array_layers: size.z,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D3,
                format: FORMAT,
                usage: wgpu::TextureUsages::TEXTURE_BINDING
                    | wgpu::TextureUsages::STORAGE_BINDING
                    | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            })
        };
        let velocity = texture("haze-sim-velocity", grid.air).create_view(&Default::default());
        let field = texture("haze-sim-field", grid.fine()).create_view(&Default::default());
        fn uniform(buffer: &wgpu::Buffer, size: u64) -> wgpu::BindingResource<'_> {
            wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                buffer,
                offset: 0,
                size: wgpu::BufferSize::new(size),
            })
        }
        let bind = crate::gpu::binding;
        let shared = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("haze-sim"),
            layout: &pipelines.shared,
            entries: &[
                bind(0, uniform(&steps, std::mem::size_of::<Step>() as u64)),
                bind(
                    1,
                    uniform(&pipelines.levels, std::mem::size_of::<Level>() as u64),
                ),
                bind(2, air.as_entire_binding()),
                bind(3, haze.as_entire_binding()),
                bind(4, hazers.as_entire_binding()),
                bind(5, heat.as_entire_binding()),
                bind(6, tiles.as_entire_binding()),
                bind(7, mg.as_entire_binding()),
                bind(8, totals.as_entire_binding()),
                bind(9, walls_buffer.as_entire_binding()),
            ],
        });
        let read = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("haze-sim-read"),
            layout: &pipelines.read,
            entries: &[
                bind(0, wgpu::BindingResource::TextureView(&velocity)),
                bind(
                    1,
                    wgpu::BindingResource::Sampler(&pipelines.velocity_sampler),
                ),
                bind(2, wgpu::BindingResource::TextureView(&noise.view)),
                bind(3, wgpu::BindingResource::Sampler(&noise.sampler)),
            ],
        });
        let write = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("haze-sim-write"),
            layout: &pipelines.write,
            entries: &[
                bind(4, wgpu::BindingResource::TextureView(&velocity)),
                bind(5, wgpu::BindingResource::TextureView(&field)),
            ],
        });
        Self {
            grid,
            key: None,
            walls: Walls::none(&grid),
            walls_buffer,
            steps,
            hazers,
            heat,
            tiles,
            field,
            shared,
            read,
            write,
            time: 0.0,
            tick: 0,
            seeded: false,
        }
    }
}

/// The search for the walls of a stage that changed, off the frame's thread.
struct Search {
    grid: Grid,
    key: u64,
    done: Receiver<Walls>,
}

#[derive(Default)]
pub(crate) struct Sim {
    state: Option<State>,
    search: Option<Search>,
}

/// Everything [`Walls::of`] reads.
fn obstacle_key(frame: &Frame) -> u64 {
    let fixtures = frame
        .draws
        .iter()
        .filter(|draw| crate::frame::is_luminaire(frame, draw))
        .count();
    crate::shadow::draws_identity(frame, crate::haze_walls::obstacles(frame))
        .wrapping_add(fixtures as u64)
}

fn domain(frame: &Frame) -> Option<Grid> {
    let cells = crate::quality::QualityBudget::of(frame.quality).haze_sim?;
    if !(frame.haze_density >= 0.001) {
        return None;
    }
    if let Some(walls) = frame.walls {
        // The room itself: its walls, floor and ceiling are the air's.
        return Grid::over(walls.min, walls.max.max(walls.min + 1.0), cells);
    }
    let bounds = frame.haze_bounds;
    let inset = Vec3::splat(BOUNDS_MARGIN_M - ROOM_MARGIN_M);
    // The floor is the air's floor: below it nothing is seen.
    let lo = (bounds.min + inset).with_z(bounds.min.z.max(0.0));
    Grid::over(lo, (bounds.max - inset).max(lo + 1.0), cells)
}

impl State {
    fn write_walls(&self, queue: &wgpu::Queue) {
        queue.write_buffer(
            &self.walls_buffer,
            0,
            bytemuck::cast_slice(&self.walls.cells),
        );
    }
}

impl Sim {
    #[cfg(test)]
    pub(crate) fn searching(&self) -> bool {
        self.search.is_some()
    }

    /// The walls of `frame`, once they are found, if the state's are not
    /// them. A `live` frame does not wait: it takes the newest found for
    /// `grid`, even as a piece is dragged and they are of a moment ago.
    fn search_walls(&mut self, frame: &Frame, grid: Grid, live: bool) -> Option<(u64, Walls)> {
        let key = obstacle_key(frame);
        if !live {
            self.search = None;
            let current = self.state.as_ref()?.key == Some(key);
            return (!current).then(|| (key, Walls::find(&Input::of(frame, grid))));
        }
        let found = self.search.as_ref().map(|search| search.done.try_recv());
        let mut walls = None;
        if !matches!(found, None | Some(Err(TryRecvError::Empty))) {
            let search = self.search.take()?;
            if let (Some(Ok(new)), true) = (found, search.grid == grid) {
                walls = Some((search.key, new));
            }
        }
        let known = walls.as_ref().map(|(key, _)| *key);
        let known = known.or(self.state.as_ref()?.key);
        if self.search.is_none() && known != Some(key) {
            let input = Input::of(frame, grid);
            let (send, done) = mpsc::channel();
            std::thread::spawn(move || {
                profiling::scope!("haze walls");
                // Nobody is left to tell when the stage is closed first.
                let _ = send.send(Walls::find(&input));
            });
            self.search = Some(Search { grid, key, done });
        }
        walls
    }

    pub(crate) fn update(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        pipelines: &Pipelines,
        noise: &crate::haze_field::HazeField,
        encoder: &mut wgpu::CommandEncoder,
        frame: &Frame,
        live: bool,
        queries: &mut crate::pass_profile::PassQueries<'_>,
    ) -> Option<Reading> {
        let Some(grid) = domain(frame) else {
            self.state = None;
            return None;
        };
        if self.state.as_ref().is_none_or(|state| state.grid != grid) {
            let state = State::new(device, pipelines, grid, noise);
            state.write_walls(queue);
            self.state = Some(state);
        }
        if let Some((key, walls)) = self.search_walls(frame, grid, live) {
            let state = self.state.as_mut().expect("allocated above");
            // A piece moved in view stands in the haze that was there. What was
            // seeded before any walls were known went through them, and a still
            // is of the stage as it is, whatever was drawn before.
            state.seeded &= live && state.key.is_some();
            (state.key, state.walls) = (Some(key), walls);
            state.write_walls(queue);
        }
        let state = self.state.as_mut().expect("allocated above");
        let sky = frame.sky.is_some();
        if sky && !state.walls.enclosed && (frame.walls.is_none() || state.key.is_none()) {
            state.seeded = false;
            return None;
        }
        let appearance = frame.haze_appearance.sanitized();
        let now = f64::from(if frame.time.is_finite() {
            frame.time
        } else {
            0.0
        });
        let dt = 1.0 / f64::from(RATE);
        let behind = now - state.time;
        let seed = !state.seeded || behind < -1e-3 || behind >= f64::from(SEEK_S);
        let steps = if seed {
            state.time = now - f64::from(WARM_UP_STEPS) * dt;
            WARM_UP_STEPS
        } else {
            let due = (behind / dt).floor() as u32;
            if due > CATCH_UP {
                // Too far behind to catch up: fall behind the clock.
                state.time = now - f64::from(CATCH_UP) * dt;
            }
            due.min(CATCH_UP)
        };
        if steps == 0 {
            return Some(reading(state));
        }

        let hazers = hazers(frame, appearance.hazer_output);
        queue.write_buffer(&state.hazers, 0, bytemuck::cast_slice(&hazers));
        let (heat, tiles) = heat(frame, &grid);
        queue.write_buffer(&state.heat, 0, bytemuck::cast_slice(&heat));
        queue.write_buffer(&state.tiles, 0, bytemuck::cast_slice(&tiles));

        let stirring = appearance.turbulence / STIRRING;
        let mut step = Step {
            air: [grid.air.x, grid.air.y, grid.air.z, grid.air_count()],
            fine: [
                grid.fine().x,
                grid.fine().y,
                grid.fine().z,
                grid.fine_count(),
            ],
            origin: grid.lo.extend(grid.cell).to_array(),
            clock: [0.0, 0.0, dt as f32, 0.0],
            controls: [stirring, stirring, appearance.heat_lift, 0.0],
            haze: [
                appearance.haze_life,
                hazers.len() as f32,
                appearance.cloud_size,
                SEED_CONTRAST,
            ],
            tiles: [
                grid.tiles().x,
                grid.tiles().y,
                grid.tiles().z,
                heat.len() as u32,
            ],
            room: [
                (state.walls.room.max(1) * 8) as f32,
                f32::from(u8::from(sky)),
                0.0,
                0.0,
            ],
            vents: state.walls.vents.map(|at| at.extend(0.0).to_array()),
        };
        let slots = steps + u32::from(seed);
        for k in 0..slots {
            // The seed's slot is the first step's: it fills both haze
            // slots, so either parity serves it.
            let n = k.saturating_sub(u32::from(seed));
            step.clock[0] = ((state.tick + u64::from(n)) & 1) as f32;
            step.clock[1] = (state.time + f64::from(n + 1) * dt) as f32;
            queue.write_buffer(
                &state.steps,
                u64::from(k) * SLOT_BYTES,
                bytemuck::bytes_of(&step),
            );
        }

        let groups = |n: u32| n.div_ceil(256);
        let cells = |n: UVec3| (n.x.div_ceil(4), n.y.div_ceil(4), n.z.div_ceil(4));
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("haze-sim"),
            timestamp_writes: queries.compute("haze-sim", None),
        });
        let air_groups = groups(grid.air_count());
        let fine_groups = groups(grid.fine_count());
        let mut slot = 0u32;
        let run = |pass: &mut wgpu::ComputePass<'_>,
                   pipeline: &wgpu::ComputePipeline,
                   second: &wgpu::BindGroup,
                   slot: u32,
                   level: u32,
                   size: (u32, u32, u32)| {
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &state.shared, &[slot * SLOT_BYTES as u32, level]);
            pass.set_bind_group(1, second, &[]);
            pass.dispatch_workgroups(size.0, size.1, size.2);
        };
        let flat = |n: u32| (n, 1, 1);
        if seed {
            run(
                &mut pass,
                &pipelines.seed_air,
                &state.read,
                0,
                0,
                flat(groups(grid.levels().max(grid.air_count()))),
            );
            run(
                &mut pass,
                &pipelines.seed_haze,
                &state.read,
                0,
                0,
                flat(fine_groups),
            );
            slot = 1;
        }
        for _ in 0..steps {
            let s = slot;
            let l = |level, color, omega| level_slot(level, color, omega);
            run(
                &mut pass,
                &pipelines.pack_velocity,
                &state.write,
                s,
                0,
                cells(grid.air),
            );
            run(
                &mut pass,
                &pipelines.advect_forward,
                &state.read,
                s,
                0,
                flat(air_groups),
            );
            run(
                &mut pass,
                &pipelines.advect_correct,
                &state.read,
                s,
                0,
                flat(air_groups),
            );
            run(
                &mut pass,
                &pipelines.curl,
                &state.read,
                s,
                0,
                flat(air_groups),
            );
            run(
                &mut pass,
                &pipelines.confine,
                &state.read,
                s,
                0,
                flat(air_groups),
            );
            run(
                &mut pass,
                &pipelines.forces,
                &state.read,
                s,
                0,
                flat(air_groups),
            );
            run(
                &mut pass,
                &pipelines.divergence,
                &state.read,
                s,
                0,
                flat(air_groups),
            );
            // The V-cycle: smooth, hand the residual down, solve the
            // coarsest level, bring the corrections back up and smooth.
            for level in 0..3 {
                let n = groups(grid.air_count() >> (3 * level));
                for _ in 0..2 {
                    for color in 0..2 {
                        run(
                            &mut pass,
                            &pipelines.relax,
                            &state.read,
                            s,
                            l(level, color, 0),
                            flat(n),
                        );
                    }
                }
                let coarser = groups(grid.air_count() >> (3 * (level + 1)));
                run(
                    &mut pass,
                    &pipelines.restrict,
                    &state.read,
                    s,
                    l(level + 1, 0, 0),
                    flat(coarser),
                );
            }
            run(
                &mut pass,
                &pipelines.solve_coarse,
                &state.read,
                s,
                0,
                (1, 1, 1),
            );
            for level in (0..3).rev() {
                let n = groups(grid.air_count() >> (3 * level));
                run(
                    &mut pass,
                    &pipelines.prolong,
                    &state.read,
                    s,
                    l(level, 0, 0),
                    flat(n),
                );
                for color in 0..2 {
                    run(
                        &mut pass,
                        &pipelines.relax,
                        &state.read,
                        s,
                        l(level, color, 0),
                        flat(n),
                    );
                }
            }
            for color in 0..2 {
                run(
                    &mut pass,
                    &pipelines.relax,
                    &state.read,
                    s,
                    l(0, color, 1),
                    flat(air_groups),
                );
            }
            run(
                &mut pass,
                &pipelines.project,
                &state.read,
                s,
                0,
                flat(air_groups),
            );
            run(
                &mut pass,
                &pipelines.haze_forward,
                &state.read,
                s,
                0,
                flat(fine_groups),
            );
            run(
                &mut pass,
                &pipelines.haze_correct,
                &state.read,
                s,
                0,
                flat(fine_groups),
            );
            run(
                &mut pass,
                &pipelines.haze_total,
                &state.read,
                s,
                0,
                flat(fine_groups),
            );
            slot += 1;
        }
        run(
            &mut pass,
            &pipelines.pack_haze,
            &state.write,
            slot - 1,
            0,
            cells(grid.fine()),
        );
        drop(pass);

        state.tick += u64::from(steps);
        state.time += f64::from(steps) * dt;
        state.seeded = true;
        Some(reading(state))
    }

    pub(crate) fn view<'a>(&'a self, idle: &'a wgpu::TextureView) -> &'a wgpu::TextureView {
        self.state.as_ref().map_or(idle, |state| &state.field)
    }
}

#[cfg(test)]
impl Sim {
    /// The haze the renderer reads, one density a haze cell, x fastest.
    pub(crate) fn read_field(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
    ) -> Option<(Grid, Vec<f32>)> {
        let state = self.state.as_ref()?;
        let size = state.grid.fine();
        let row = (size.x * 8).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: u64::from(row * size.y * size.z),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: state.field.texture(),
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row),
                    rows_per_image: Some(size.y),
                },
            },
            wgpu::Extent3d {
                width: size.x,
                height: size.y,
                depth_or_array_layers: size.z,
            },
        );
        queue.submit([encoder.finish()]);
        buffer.slice(..).map_async(wgpu::MapMode::Read, |_| {});
        device.poll(wgpu::PollType::wait_indefinitely()).ok()?;
        let bytes = buffer.slice(..).get_mapped_range().ok()?;
        let mut out = Vec::with_capacity((size.x * size.y * size.z) as usize);
        for z in 0..size.z {
            for y in 0..size.y {
                let start = ((z * size.y + y) * row) as usize;
                for x in 0..size.x as usize {
                    let at = start + x * 8;
                    out.push(half_to_f32(u16::from_le_bytes([bytes[at], bytes[at + 1]])));
                }
            }
        }
        Some((state.grid, out))
    }
}

#[cfg(test)]
fn half_to_f32(h: u16) -> f32 {
    let sign = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exponent = i32::from((h >> 10) & 0x1f);
    let mantissa = f32::from(h & 0x3ff);
    sign * match exponent {
        0 => mantissa * 2f32.powi(-24),
        31 => f32::INFINITY,
        _ => (1.0 + mantissa / 1024.0) * 2f32.powi(exponent - 15),
    }
}

fn reading(state: &State) -> Reading {
    Reading {
        lo: state.grid.lo,
        hi: state.grid.hi(),
        inset: 0.25 * state.grid.cell,
    }
}

/// With none, nothing puffs: the house air
/// brings all the room's haze in.
fn hazers(frame: &Frame, output: f32) -> Vec<GpuHazer> {
    let placed: Vec<(Vec3, Vec3)> = frame
        .hazers
        .iter()
        .take(MAX_HAZERS)
        // A hazer throws along the floor, a little up, whichever way its
        // body faces.
        .map(|h| {
            let level = h.direction.with_z(0.0).normalize_or(Vec3::X);
            (h.position, (level + Vec3::Z * 0.3).normalize())
        })
        .collect();
    let cycles: Vec<(f32, f32)> = (0..placed.len())
        .map(|m| {
            let golden = |seed: f32| (m as f32 * 0.618_034 + seed).fract();
            let period = 6.0 + 6.0 * golden(0.3);
            (period, period * golden(0.7))
        })
        .collect();
    placed
        .iter()
        .zip(&cycles)
        .map(|(&(at, aim), &(period, phase))| GpuHazer {
            at: at.extend(HAZER_RATE * output).to_array(),
            aim: aim.extend(period).to_array(),
            cycle: [phase, 0.0, 0.0, 0.0],
        })
        .collect()
}

/// The rig's heat, and which tiles each source reaches: a start per tile,
/// one past the last, then the lists.
fn heat(frame: &Frame, grid: &Grid) -> (Vec<[f32; 4]>, Vec<u32>) {
    let units = luma_scene::luminaire::LUMENS_PER_UNIT;
    let mut sources: Vec<[f32; 4]> = frame
        .fixture_cones
        .iter()
        .map(|c| {
            let watts = (c.intensity.max(0.0) * units / LUMENS_PER_WATT).min(MAX_HEAT_W);
            c.position.extend(watts).to_array()
        })
        .chain(
            frame
                .lasers
                .iter()
                .map(|l| l.origin.extend(LASER_HEAT_W).to_array()),
        )
        .filter(|s| s[3] > 1.0 && s.iter().all(|v| v.is_finite()))
        .collect();
    sources.truncate(MAX_HEAT);
    let tiles = grid.tiles();
    let tile_count = (tiles.x * tiles.y * tiles.z) as usize;
    let width = (0.75 * grid.cell).max(0.35);
    let reach = 3.0 * width;
    let tile_size = 8.0 * grid.cell;
    let span = |p: Vec3| {
        let lo = ((p - reach - grid.lo) / tile_size)
            .floor()
            .max(Vec3::ZERO)
            .as_uvec3();
        let hi = ((p + reach - grid.lo) / tile_size)
            .floor()
            .as_ivec3()
            .min(tiles.as_ivec3() - 1);
        (lo, hi)
    };
    let mut lists: Vec<Vec<u32>> = vec![Vec::new(); tile_count];
    for (k, s) in sources.iter().enumerate() {
        let (lo, hi) = span(Vec3::new(s[0], s[1], s[2]));
        if hi.min_element() < 0 {
            continue;
        }
        let hi = hi.as_uvec3();
        for z in lo.z..=hi.z {
            for y in lo.y..=hi.y {
                for x in lo.x..=hi.x {
                    lists[((z * tiles.y + y) * tiles.x + x) as usize].push(k as u32);
                }
            }
        }
    }
    let mut out = Vec::with_capacity(tile_count + 1 + sources.len() * 8);
    let mut start = tile_count as u32 + 1;
    for list in &lists {
        out.push(start);
        start += list.len() as u32;
    }
    out.push(start);
    for list in lists {
        out.extend(list);
    }
    if sources.is_empty() {
        sources.push([0.0; 4]);
    }
    (sources, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_grid_spends_its_cells_and_covers_its_domain() {
        let cells = 400_000.0;
        for extent in [
            Vec3::new(32.0, 32.0, 24.0),
            Vec3::new(80.0, 20.0, 15.0),
            Vec3::splat(3.0),
        ] {
            let grid = Grid::over(Vec3::ZERO, extent, cells).unwrap();
            assert!(grid.air_count() / 512 <= COARSE_MAX);
            assert!(
                grid.air_count() as f32 > 0.5 * cells,
                "{extent} gave {:?}",
                grid.air
            );
            assert!((grid.hi() - extent).min_element() >= 0.0);
            assert_eq!(grid.air % 8, UVec3::ZERO);
        }
    }
}
