//! Fog in a bar ([`luma_core::stage_links::fog`]): stable fluids (Stam's
//! semi-Lagrangian advection and a pressure projection) on a grid of one cell
//! per device pixel of the bar, stepped on the GPU each frame the bar is
//! drawn (`fog_sim.wgsl`) and lit by the bar's own colours (`fog.wgsl`).
//!
//! The bar is whole from its first frame, and empty. Fog pours in at its
//! left end, quicker and quicker, the air ahead of it giving way as it
//! comes, and crashes into the far end; the swirls that starts coast on,
//! slowing a little, long after. What stays on the CPU is the clock and
//! where the fog's front is.

use luma_core::stage_links::fog::ramp;

/// The longest step taken: a frame longer than this (a window that slept)
/// is not caught up.
const LONGEST: f32 = 1.0 / 30.0;
/// Red and black sweeps of the pressure solve each step. The pressure is kept
/// from step to step, so a few sweeps finish what the last step began.
const SWEEPS: u32 = 20;
/// How fast the flow loses its speed, a second: little, so the swirls the
/// pour starts coast on.
const DRAG: f32 = 0.08;
const LARGEST: [u32; 2] = [1024, 64];
/// How fast the fog's own time runs against the clock's; the pour keeps
/// the clock's.
const TEMPO: f32 = 0.5;
/// Seconds the fog takes to reach the far end, thin.
const POUR: f32 = 0.5;
/// Seconds from the start for it to thicken in full.
const FILL: f32 = 1.8;
/// Seconds the crash at the far end takes to die down.
const CRASH: f32 = 0.15;
/// Seconds after the crash over which any gaps it left fill in.
const SETTLE: f32 = 1.2;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub(crate) struct Params {
    size: [u32; 2],
    dt: f32,
    t: f32,
    /// How hard the fog pours in, from 1 down to 0 once it has.
    pour: f32,
    still: f32,
    relax: f32,
    confine: f32,
    keep: f32,
    /// Cells, and cells a second: the fog's front and how fast it moves,
    /// now and a step ago.
    front: f32,
    push: f32,
    was_front: f32,
    was_push: f32,
    /// Cells a second: how hard the fog rebounds off the far end.
    crash: f32,
    /// From 0 to 1 over the second after the crash: how far gaps it left
    /// may fill in.
    settle: f32,
    /// From 0 to 1 over [`FILL`]: how thick the fog has grown.
    fill: f32,
    /// WGSL rounds a uniform struct up to 16 bytes.
    _pad: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Sim {
    /// Cells across and down: the bar's device pixels when it first showed.
    size: [u32; 2],
    /// Seconds since the bar appeared.
    t: f32,
    /// No step has run: the grid starts empty.
    fresh: bool,
}

impl Sim {
    /// `rect`: the bar in device pixels.
    pub(crate) fn new(rect: [f32; 4]) -> Self {
        let cells = |pixels: f32, most: u32| (pixels.round() as u32).clamp(4, most);
        Self {
            size: [cells(rect[2], LARGEST[0]), cells(rect[3], LARGEST[1])],
            t: 0.0,
            fresh: true,
        }
    }

    /// How hard the fog pours in: 1 until it reaches the far end, then 0.
    pub(crate) fn pour(&self) -> f32 {
        if self.t < POUR { 1.0 } else { 0.0 }
    }

    /// The next step's parameters, `dt` seconds on. `still` (reduced motion):
    /// the bar is full and the fog does not move.
    pub(crate) fn advance(&mut self, dt: f32, still: bool) -> Params {
        if still {
            self.t = self.t.max(FILL.max(POUR + SETTLE));
        }
        let dt = if still { 0.0 } else { dt.clamp(0.0, LONGEST) };
        let w = self.size[0] as f32;
        // Cells: the fog's front `t` seconds in, from the left end to the far
        // one at [`POUR`], quicker and quicker.
        let front = |t: f32| w * (t / POUR).clamp(0.0, 1.0).powf(1.6);
        // Cells a fog-second, over the step to `t`: the fog keeps its own,
        // slower time.
        let speed = |t: f32| {
            if dt > 0.0 {
                (front(t) - front(t - dt)) / (dt * TEMPO)
            } else {
                0.0
            }
        };
        let (was_front, was_push) = (front(self.t), speed(self.t));
        self.t += dt;
        let (push, front) = (speed(self.t), front(self.t));
        // As fast as the front hit, dying down.
        let hit = 1.6 * w / (POUR * TEMPO);
        let crash = if self.t > POUR {
            hit * (-(self.t - POUR) / CRASH).exp()
        } else {
            0.0
        };
        let dt = dt * TEMPO;
        Params {
            size: self.size,
            dt,
            t: self.t * TEMPO,
            pour: self.pour(),
            front,
            push,
            was_front,
            was_push,
            crash,
            settle: ((self.t - POUR) / SETTLE).clamp(0.0, 1.0),
            fill: {
                let f = (self.t / FILL).clamp(0.0, 1.0);
                f * f * (3.0 - 2.0 * f)
            },
            still: if still { 1.0 } else { 0.0 },
            relax: 1.0 - (-1.2 * dt).exp(),
            // Not while it pours: the pour's shear would ripple into teeth.
            confine: 1.5 * ((self.t - POUR) / SETTLE).clamp(0.0, 1.0),
            keep: (-DRAG * dt).exp(),
            _pad: 0.0,
        }
    }
}

/// The fog slot this frame: where Rune paints it, and what lights it.
pub(crate) struct Shown {
    pub index: u32,
    pub ramp: [[f32; 3]; 3],
}

impl Shown {
    pub(crate) fn new(index: u32, data: [f32; 4]) -> Self {
        Self {
            index,
            ramp: ramp(data),
        }
    }
}

const FOG: &str = include_str!("fog.wgsl");
const FOG_SIM: &str = include_str!("fog_sim.wgsl");

/// A step's passes in order; `relax` runs [`SWEEPS`] times over, red then
/// black.
const PASSES: [&str; 8] = [
    "splat",
    "advect_velocity",
    "curl",
    "confine",
    "divergence",
    "relax",
    "project",
    "advect_density",
];

/// The sim's buffers, for one grid size.
struct Grid {
    size: [u32; 2],
    params: wgpu::Buffer,
    fog: wgpu::Buffer,
    carried_fog: wgpu::Buffer,
    sim: wgpu::BindGroup,
    draw: wgpu::BindGroup,
}

impl Grid {
    fn new(
        device: &wgpu::Device,
        sim_layout: &wgpu::BindGroupLayout,
        draw_layout: &wgpu::BindGroupLayout,
        size: [u32; 2],
    ) -> Self {
        let cells = u64::from(size[0] * size[1]);
        // Zeroed: the bar starts empty and still.
        let buffer = |label, bytes: u64| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: cells * bytes,
                usage: wgpu::BufferUsages::STORAGE
                    | wgpu::BufferUsages::COPY_SRC
                    | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        let params = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("fog-params"),
            size: std::mem::size_of::<Params>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let velocity = buffer("fog-velocity", 8);
        let carried = buffer("fog-carried", 8);
        let fog = buffer("fog-density", 4);
        let carried_fog = buffer("fog-carried-density", 4);
        let pressure = buffer("fog-pressure", 4);
        let scratch = buffer("fog-scratch", 4);
        let entries: Vec<_> = [
            &params,
            &velocity,
            &carried,
            &fog,
            &carried_fog,
            &pressure,
            &scratch,
        ]
        .iter()
        .enumerate()
        .map(|(binding, buffer)| wgpu::BindGroupEntry {
            binding: binding as u32,
            resource: buffer.as_entire_binding(),
        })
        .collect();
        let sim = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("fog-sim"),
            layout: sim_layout,
            entries: &entries,
        });
        let draw = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("fog-draw"),
            layout: draw_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: fog.as_entire_binding(),
            }],
        });
        Self {
            size,
            params,
            fog,
            carried_fog,
            sim,
            draw,
        }
    }
}

pub(crate) struct Paint {
    module: wgpu::ShaderModule,
    sim_layout: wgpu::BindGroupLayout,
    draw_layout: wgpu::BindGroupLayout,
    passes: Vec<wgpu::ComputePipeline>,
    pipelines: Vec<(wgpu::TextureFormat, wgpu::RenderPipeline)>,
    grid: Option<Grid>,
}

impl Paint {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("fog"),
            source: wgpu::ShaderSource::Wgsl(FOG.into()),
        });
        let sim_module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("fog-sim"),
            source: wgpu::ShaderSource::Wgsl(FOG_SIM.into()),
        });
        let storage = |binding, visibility, read_only| wgpu::BindGroupLayoutEntry {
            binding,
            visibility,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Storage { read_only },
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };
        let mut entries = vec![wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        }];
        entries.extend((1..7).map(|binding| storage(binding, wgpu::ShaderStages::COMPUTE, false)));
        let sim_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("fog-sim"),
            entries: &entries,
        });
        let draw_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("fog-draw"),
            entries: &[storage(0, wgpu::ShaderStages::FRAGMENT, true)],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("fog-sim"),
            bind_group_layouts: &[Some(&sim_layout)],
            immediate_size: 4,
        });
        let passes = PASSES
            .iter()
            .map(|entry| {
                device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                    label: Some(entry),
                    layout: Some(&layout),
                    module: &sim_module,
                    entry_point: Some(entry),
                    compilation_options: Default::default(),
                    cache: None,
                })
            })
            .collect();
        Self {
            module,
            sim_layout,
            draw_layout,
            passes,
            pipelines: Vec::new(),
            grid: None,
        }
    }

    /// Encodes one step of `sim`, starting its grid over when it is new.
    pub(crate) fn step(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        sim: &mut Sim,
        params: &Params,
    ) {
        if sim.fresh || self.grid.as_ref().is_none_or(|grid| grid.size != sim.size) {
            self.grid = Some(Grid::new(
                device,
                &self.sim_layout,
                &self.draw_layout,
                sim.size,
            ));
            sim.fresh = false;
        }
        let Some(grid) = &self.grid else {
            return;
        };
        queue.write_buffer(&grid.params, 0, bytemuck::bytes_of(params));
        let groups = [grid.size[0].div_ceil(16), grid.size[1].div_ceil(4)];
        let still = params.still > 0.5;
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("fog"),
            timestamp_writes: None,
        });
        pass.set_bind_group(0, &grid.sim, &[]);
        let passes = if still { 1 } else { PASSES.len() };
        for (name, pipeline) in PASSES.iter().zip(&self.passes).take(passes) {
            pass.set_pipeline(pipeline);
            let sweeps = if *name == "relax" { SWEEPS * 2 } else { 1 };
            for sweep in 0..sweeps {
                // Which cells `relax` updates; no other pass reads it.
                pass.set_immediates(0, &(sweep % 2).to_le_bytes());
                pass.dispatch_workgroups(groups[0], groups[1], 1);
            }
        }
        drop(pass);
        if !still {
            let bytes = u64::from(grid.size[0] * grid.size[1]) * 4;
            encoder.copy_buffer_to_buffer(&grid.carried_fog, 0, &grid.fog, 0, bytes);
        }
    }

    pub(crate) fn pipeline(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) {
        if self.pipelines.iter().any(|(f, _)| *f == format) {
            return;
        }
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("fog"),
            bind_group_layouts: &[Some(&self.draw_layout)],
            immediate_size: 96,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("fog"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &self.module,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &self.module,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleStrip,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        });
        self.pipelines.push((format, pipeline));
    }

    pub(crate) fn draw(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        site: &rune::render::EffectSite<'_>,
        shown: &Shown,
    ) {
        let (Some((_, pipeline)), Some(grid)) = (
            self.pipelines.iter().find(|(f, _)| *f == site.format),
            &self.grid,
        ) else {
            return;
        };
        let [x, y, w, h] = site.instance.rect;
        let [c0, c1, c2] = shown.ramp;
        let place: [f32; 24] = [
            x - site.origin[0],
            y - site.origin[1],
            w,
            h,
            site.size[0] as f32,
            site.size[1] as f32,
            if site.srgb_blend { 1.0 } else { 0.0 },
            site.opacity,
            c0[0],
            c0[1],
            c0[2],
            0.0,
            c1[0],
            c1[1],
            c1[2],
            0.0,
            c2[0],
            c2[1],
            c2[2],
            0.0,
            grid.size[0] as f32,
            grid.size[1] as f32,
            0.0,
            0.0,
        ];
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &grid.draw, &[]);
        pass.set_immediates(0, bytemuck::cast_slice(&place));
        pass.draw(0..4, 0..1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BAR: [f32; 4] = [0.0, 0.0, 392.0, 16.0];
    const FRAME: f32 = 1.0 / 60.0;

    #[test]
    fn it_pours_for_a_while_then_stops_for_good() {
        let mut sim = Sim::new(BAR);
        assert_eq!(sim.advance(FRAME, false).pour, 1.0);
        let mut last = 1.0;
        for _ in 0..240 {
            let pour = sim.advance(FRAME, false).pour;
            assert!(pour <= last, "it poured harder again");
            last = pour;
        }
        assert_eq!(last, 0.0);
    }

    #[test]
    fn the_grid_is_the_bar_in_device_pixels_within_bounds() {
        assert_eq!(Sim::new(BAR).size, [392, 16]);
        assert_eq!(Sim::new([0.0, 0.0, 9000.0, 1.0]).size, [LARGEST[0], 4]);
    }

    #[test]
    fn a_long_frame_is_not_caught_up() {
        let mut slept = Sim::new(BAR);
        let params = slept.advance(10.0, false);
        assert!(params.dt <= LONGEST);
    }

    #[test]
    fn under_reduced_motion_it_is_full_and_still() {
        let mut sim = Sim::new(BAR);
        let params = sim.advance(FRAME, true);
        assert_eq!(params.pour, 0.0);
        assert_eq!(params.dt, 0.0);
    }

    fn device() -> Option<(wgpu::Device, wgpu::Queue)> {
        let instance = wgpu::Instance::default();
        let adapter =
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
                .ok()?;
        let limits = wgpu::Limits {
            max_immediate_size: 128,
            ..Default::default()
        };
        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            required_features: wgpu::Features::IMMEDIATES,
            required_limits: limits,
            ..Default::default()
        }))
        .ok()
    }

    /// Runs `frames` steps, one submission each as one frame each (a step
    /// writes its parameters before its passes run), and reads the fog back.
    fn run(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        paint: &mut Paint,
        sim: &mut Sim,
        frames: usize,
    ) -> Vec<f32> {
        for _ in 0..frames {
            let mut encoder = device.create_command_encoder(&Default::default());
            let params = sim.advance(FRAME, false);
            paint.step(device, queue, &mut encoder, sim, &params);
            queue.submit([encoder.finish()]);
        }
        let grid = paint.grid.as_ref().expect("a grid");
        let bytes = u64::from(grid.size[0] * grid.size[1]) * 4;
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: bytes,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&Default::default());
        encoder.copy_buffer_to_buffer(&grid.fog, 0, &readback, 0, bytes);
        queue.submit([encoder.finish()]);
        readback.slice(..).map_async(wgpu::MapMode::Read, |_| {});
        device
            .poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: None,
            })
            .expect("poll");
        let fog =
            bytemuck::cast_slice(&readback.slice(..).get_mapped_range().expect("mapped")).to_vec();
        fog
    }

    #[test]
    fn on_the_gpu_it_pours_in_from_the_left_reaches_the_far_end_and_keeps_moving() {
        let Some((device, queue)) = device() else {
            eprintln!("no GPU device; skipping");
            return;
        };
        let mut paint = Paint::new(&device);
        let mut sim = Sim::new(BAR);
        let [w, h] = sim.size.map(|cells| cells as usize);
        let fog_in = |fog: &[f32], xs: std::ops::Range<usize>| {
            (0..h).any(|y| xs.clone().any(|x| fog[y * w + x] > 0.05))
        };

        let early = run(&device, &queue, &mut paint, &mut sim, 6);
        assert!(fog_in(&early, 0..4), "nothing poured at the left end");
        assert!(!fog_in(&early, w / 2..w), "fog started on the right");

        // It crashes into the far end, then rolls back off it.
        let reached = (0..40).any(|_| {
            let fog = run(&device, &queue, &mut paint, &mut sim, 1);
            fog_in(&fog, w - 8..w)
        });
        assert!(reached, "the fog never reached the far end");

        let settled = run(&device, &queue, &mut paint, &mut sim, 600);
        assert!(
            settled
                .iter()
                .all(|d| d.is_finite() && (0.0..=1.6 + 1e-4).contains(d))
        );
        let covered = settled.iter().filter(|d| **d > 0.05).count();
        assert!(
            covered * 10 > w * h * 9,
            "it never filled: {covered} of {}",
            w * h
        );
        let later = run(&device, &queue, &mut paint, &mut sim, 30);
        let moved: f32 = settled.iter().zip(&later).map(|(a, b)| (a - b).abs()).sum();
        assert!(moved > 1.0, "the fog stopped: {moved}");
        let (low, high) = later
            .iter()
            .fold((f32::MAX, f32::MIN), |(lo, hi), d| (lo.min(*d), hi.max(*d)));
        assert!(high - low > 0.1, "the fog went flat: {low}..{high}");
    }
}
