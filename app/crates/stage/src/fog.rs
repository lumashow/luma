//! Fog in a bar ([`luma_core::stage_links::fog`]): a small stable-fluids grid
//! (Stam's semi-Lagrangian advection and a pressure projection) with motes
//! carried along it, stepped on the CPU each frame the bar is drawn and lit on
//! the GPU by the bar's own colours.
//!
//! The fog pours in when the bar first appears: a jet at the front pushes it
//! from the empty end to the value along the app's spring, and then it keeps
//! moving on its own, stirred by slow divergence-free currents and the odd
//! puff. A grid of under a thousand cells costs microseconds a step.

use luma_core::stage_links::fog::ramp;
use luma_ui::motion;

/// Cells along the bar and across it: a bar is about twenty-five times as
/// long as it is tall, and its swirls are what moves along it.
pub(crate) const NX: usize = 96;
pub(crate) const NY: usize = 8;
pub(crate) const MOTES: usize = 16;

/// The density the fog rests at, and the most a puff piles up.
const BASE: f32 = 0.55;
const DENSEST: f32 = 1.6;
/// Cells a second: the fastest any of it moves.
const FASTEST: f32 = 40.0;
const STEP: f32 = 1.0 / 60.0;
const SWEEPS: usize = 24;
const RELAX: f32 = 1.9;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Mote {
    x: f32,
    y: f32,
    age: f32,
    life: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Sim {
    /// Cells a second across each cell's left face, and down across its top
    /// one: the faces of the first column and the first row are the tube's
    /// walls, and so are the faces past the last ones, which are not stored.
    u: Vec<f32>,
    v: Vec<f32>,
    d: Vec<f32>,
    scratch: [Vec<f32>; 3],
    motes: [Mote; MOTES],
    /// Seconds since the bar appeared.
    t: f32,
    /// Seconds until the next puff.
    puff_in: f32,
    seed: u32,
}

fn at(i: usize, j: usize) -> usize {
    j * NX + i
}

/// The app's one curve ([`motion::spring`]): the step response of a spring
/// with damping ratio 0.9 that settles over `ms`.
fn spring(ms: u64, t: f32) -> f32 {
    let zeta: f32 = 0.9;
    let omega = 8.480_845 / (ms as f32 / 1000.0);
    let damped = omega * (1.0 - zeta * zeta).sqrt();
    let decay = (-zeta * omega * t).exp();
    let x = 1.0 - decay * ((damped * t).cos() + zeta * omega / damped * (damped * t).sin());
    if t <= 0.0 { 0.0 } else { x.clamp(0.0, 1.0) }
}

/// Bilinear sample of a cell-centred field at `(x, y)` in cells.
fn sample(field: &[f32], x: f32, y: f32) -> f32 {
    let x = (x - 0.5).clamp(0.0, (NX - 1) as f32);
    let y = (y - 0.5).clamp(0.0, (NY - 1) as f32);
    let (i, j) = (x.floor() as usize, y.floor() as usize);
    let (i1, j1) = ((i + 1).min(NX - 1), (j + 1).min(NY - 1));
    let (fx, fy) = (x - i as f32, y - j as f32);
    let top = field[at(i, j)] * (1.0 - fx) + field[at(i1, j)] * fx;
    let bottom = field[at(i, j1)] * (1.0 - fx) + field[at(i1, j1)] * fx;
    top * (1.0 - fy) + bottom * fy
}

impl Sim {
    pub(crate) fn new() -> Self {
        let cells = NX * NY;
        let mut sim = Self {
            u: vec![0.0; cells],
            v: vec![0.0; cells],
            d: vec![0.0; cells],
            scratch: [vec![0.0; cells], vec![0.0; cells], vec![0.0; cells]],
            motes: [Mote {
                x: 0.0,
                y: 0.0,
                age: 0.0,
                life: 0.0,
            }; MOTES],
            t: 0.0,
            puff_in: 0.3,
            seed: 0x9e37_79b9,
        };
        for k in 0..MOTES {
            sim.motes[k] = sim.mote(0.0);
            // Not all born together, so they don't all fade at once.
            sim.motes[k].age = sim.random() * sim.motes[k].life;
        }
        sim
    }

    /// How far the fog has poured, from 0 (empty) to 1 (at the value).
    pub(crate) fn front(&self) -> f32 {
        spring(motion::SWEEP_MS, self.t)
    }

    pub(crate) fn time(&self) -> f32 {
        self.t
    }

    /// Under reduced motion the bar is full and still.
    pub(crate) fn still(&mut self) {
        self.t = self.t.max(motion::SWEEP_MS as f32 / 1000.0);
        self.u.fill(0.0);
        self.v.fill(0.0);
        self.d.fill(BASE);
        for mote in &mut self.motes {
            mote.age = mote.life;
        }
    }

    /// `dt` in seconds; a long frame is taken in steps a sixtieth long, and
    /// one longer than a few of those (a window that slept) is not caught up.
    pub(crate) fn advance(&mut self, dt: f32) {
        let mut left = dt.clamp(0.0, 4.0 * STEP);
        while left > 1e-4 {
            let step = left.min(STEP);
            self.step(step);
            left -= step;
        }
    }

    fn step(&mut self, dt: f32) {
        let from = self.front() * NX as f32;
        self.t += dt;
        let edge = self.front() * NX as f32;
        self.force(dt, from, edge);
        self.advect_velocity(dt);
        self.project();
        self.advect_density(dt);
        self.tend(dt, edge);
        self.carry_motes(dt, edge);
    }

    /// `from` and `edge`: where the front was a step ago and where it is.
    fn force(&mut self, dt: f32, from: f32, edge: f32) {
        let t = self.t;
        // The jet that pours it: as strong as the front is quick, over at
        // least what the front crossed this step, so a quick front leaves
        // no gaps behind it.
        let jet = (edge - from) / dt * 1.6;
        let band = (edge - from + 1.0).max(5.0);
        for j in 0..NY {
            let y = j as f32 + 0.5;
            let across = (std::f32::consts::PI * y / NY as f32).sin();
            for i in 0..NX {
                let x = i as f32 + 0.5;
                let k = at(i, j);
                let behind = edge - x;
                if (0.0..band).contains(&behind) {
                    self.u[k] += jet * dt * across;
                }
                // Fog arrives a little denser than it rests.
                if x > from - 0.5 && x <= edge {
                    self.d[k] = self.d[k].max(BASE * 1.3);
                }
                // A stream function that vanishes at the walls; its curl is
                // a current that neither gathers nor spreads the fog.
                let (sx, cx) = (x * 0.21 - t * 0.9, x * 0.083 + t * 0.47);
                let wall = (std::f32::consts::PI * y / NY as f32).sin();
                let dpsi_dx = 0.21 * sx.cos() * 1.0 + 0.083 * 0.8 * (cx + 1.3).cos();
                let dpsi_dy = (std::f32::consts::PI / NY as f32)
                    * (std::f32::consts::PI * y / NY as f32).cos()
                    * (sx.sin() + 0.8 * (cx + 1.3).sin());
                let stir = 22.0;
                self.u[k] += stir * dt * dpsi_dy;
                self.v[k] -= stir * dt * dpsi_dx * wall;
            }
        }
    }

    fn advect_velocity(&mut self, dt: f32) {
        let [u0, v0, _] = &mut self.scratch;
        u0.copy_from_slice(&self.u);
        v0.copy_from_slice(&self.v);
        for j in 0..NY {
            for i in 0..NX {
                let k = at(i, j);
                let x = i as f32 + 0.5 - dt * u0[k];
                let y = j as f32 + 0.5 - dt * v0[k];
                self.u[k] = sample(u0, x, y).clamp(-FASTEST, FASTEST);
                self.v[k] = sample(v0, x, y).clamp(-FASTEST, FASTEST);
            }
        }
    }

    /// What flows out of a cell less what flows in: fog piles up where it is
    /// below zero and thins where it is above.
    fn divergence(&self, i: usize, j: usize) -> f32 {
        let right = if i + 1 < NX {
            self.u[at(i + 1, j)]
        } else {
            0.0
        };
        let below = if j + 1 < NY {
            self.v[at(i, j + 1)]
        } else {
            0.0
        };
        right - self.u[at(i, j)] + below - self.v[at(i, j)]
    }

    /// Takes out the part of the flow that would pile fog up or thin it, so
    /// what is left swirls. Divergence and the pressure gradient are taken
    /// across the same faces, so a solved pressure leaves none.
    fn project(&mut self) {
        // The tube's walls: nothing passes through its ends or its sides.
        for j in 0..NY {
            self.u[at(0, j)] = 0.0;
        }
        for i in 0..NX {
            self.v[at(i, 0)] = 0.0;
        }
        let mut div = std::mem::take(&mut self.scratch[2]);
        for j in 0..NY {
            for i in 0..NX {
                div[at(i, j)] = self.divergence(i, j);
            }
        }
        // Over-relaxed Gauss-Seidel: plain sweeps barely move the long waves
        // of a tube twelve times longer than it is tall.
        let p = &mut self.scratch[0];
        p.fill(0.0);
        for _ in 0..SWEEPS {
            for j in 0..NY {
                for i in 0..NX {
                    let k = at(i, j);
                    let (mut around, mut faces) = (0.0, 0.0);
                    for (open, n) in [
                        (i > 0, k.wrapping_sub(1)),
                        (i + 1 < NX, k + 1),
                        (j > 0, k.wrapping_sub(NX)),
                        (j + 1 < NY, k + NX),
                    ] {
                        if open {
                            around += p[n];
                            faces += 1.0;
                        }
                    }
                    let solved = (around - div[k]) / faces;
                    p[k] += RELAX * (solved - p[k]);
                }
            }
        }
        for j in 0..NY {
            for i in 0..NX {
                let k = at(i, j);
                if i > 0 {
                    self.u[k] -= p[k] - p[at(i - 1, j)];
                }
                if j > 0 {
                    self.v[k] -= p[k] - p[at(i, j - 1)];
                }
            }
        }
        self.scratch[2] = div;
    }

    fn advect_density(&mut self, dt: f32) {
        let [d0, ..] = &mut self.scratch;
        d0.copy_from_slice(&self.d);
        for j in 0..NY {
            for i in 0..NX {
                let k = at(i, j);
                let x = i as f32 + 0.5 - dt * self.u[k];
                let y = j as f32 + 0.5 - dt * self.v[k];
                self.d[k] = sample(d0, x, y);
            }
        }
    }

    /// Keeps the poured fog near its resting density without stilling it,
    /// and none of it past the front.
    fn tend(&mut self, dt: f32, edge: f32) {
        self.puff_in -= dt;
        if self.puff_in <= 0.0 && edge > 4.0 {
            self.puff_in = 0.25 + 0.5 * self.random();
            let (cx, cy) = (
                self.random() * (edge - 2.0) + 1.0,
                self.random() * NY as f32,
            );
            let spin = (self.random() - 0.5) * 30.0;
            // Most puffs thicken it; some open a thin pocket.
            let amount = if self.random() < 0.4 { -0.35 } else { 0.5 };
            for j in 0..NY {
                for i in 0..NX {
                    let (dx, dy) = (i as f32 + 0.5 - cx, j as f32 + 0.5 - cy);
                    let falloff = (-(dx * dx + dy * dy) / 9.0).exp();
                    let k = at(i, j);
                    self.d[k] += amount * falloff;
                    self.u[k] += -dy * spin * falloff * 0.2;
                    self.v[k] += dx * spin * falloff * 0.2;
                }
            }
        }
        let relax = (1.0 - (-0.35 * dt).exp()).clamp(0.0, 1.0);
        for j in 0..NY {
            for i in 0..NX {
                let k = at(i, j);
                if i as f32 + 0.5 > edge + 1.0 {
                    self.d[k] = 0.0;
                } else {
                    self.d[k] += (BASE - self.d[k]) * relax;
                    self.d[k] = self.d[k].clamp(0.0, DENSEST);
                }
            }
        }
    }

    fn carry_motes(&mut self, dt: f32, edge: f32) {
        for k in 0..MOTES {
            let mut mote = self.motes[k];
            mote.age += dt;
            if mote.age >= mote.life || mote.x > edge {
                mote = self.mote(edge);
            } else {
                let jitter = (self.random() - 0.5, self.random() - 0.5);
                mote.x += dt * (sample(&self.u, mote.x, mote.y) + 1.5) + jitter.0 * 0.05;
                mote.y += dt * sample(&self.v, mote.x, mote.y) + jitter.1 * 0.05;
                mote.x = mote.x.clamp(0.5, NX as f32 - 0.5);
                mote.y = mote.y.clamp(1.0, NY as f32 - 1.0);
            }
            self.motes[k] = mote;
        }
    }

    /// A mote born somewhere behind `edge` (nowhere yet if there is no room).
    /// One born while the front is short lives as briefly as the room is
    /// small, so the motes spread with the fog instead of crowding its start.
    fn mote(&mut self, edge: f32) -> Mote {
        let room = (edge - 1.0).max(0.0);
        let share = room / (NX - 1) as f32;
        Mote {
            x: 0.5 + self.random() * room,
            y: 1.0 + self.random() * (NY as f32 - 2.0),
            age: 0.0,
            life: (1.2 + 2.0 * self.random()) * share,
        }
    }

    fn random(&mut self) -> f32 {
        self.seed ^= self.seed << 13;
        self.seed ^= self.seed >> 17;
        self.seed ^= self.seed << 5;
        (self.seed >> 8) as f32 / (1u32 << 24) as f32
    }

    /// Each cell's density, velocity and curl, then each mote's place (as a
    /// fraction of the bar) and how lit it is: what [`FOG`] reads.
    fn write(&self, out: &mut Vec<[f32; 4]>) {
        out.clear();
        for j in 0..NY {
            for i in 0..NX {
                let k = at(i, j);
                let (l, r) = (at(i.saturating_sub(1), j), at((i + 1).min(NX - 1), j));
                let (b, t) = (at(i, j.saturating_sub(1)), at(i, (j + 1).min(NY - 1)));
                let curl = 0.5 * (self.v[r] - self.v[l] - self.u[t] + self.u[b]);
                out.push([self.d[k], self.u[k], self.v[k], curl]);
            }
        }
        for mote in &self.motes {
            let lit = if mote.life > 0.0 {
                (std::f32::consts::PI * (mote.age / mote.life).clamp(0.0, 1.0)).sin()
            } else {
                0.0
            };
            out.push([mote.x / NX as f32, mote.y / NY as f32, lit, 0.0]);
        }
    }
}

/// The fog slot this frame: where Rune paints it, and what lights it.
pub(crate) struct Shown {
    pub index: u32,
    pub front: f32,
    pub time: f32,
    pub ramp: [[f32; 3]; 3],
}

impl Shown {
    pub(crate) fn new(index: u32, data: [f32; 4], sim: &Sim) -> Self {
        Self {
            index,
            front: sim.front(),
            time: sim.time(),
            ramp: ramp(data),
        }
    }
}

const FOG: &str = include_str!("fog.wgsl");

pub(crate) struct Paint {
    module: wgpu::ShaderModule,
    layout: wgpu::BindGroupLayout,
    buffer: wgpu::Buffer,
    group: wgpu::BindGroup,
    pipelines: Vec<(wgpu::TextureFormat, wgpu::RenderPipeline)>,
    staged: Vec<[f32; 4]>,
}

impl Paint {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("fog"),
            source: wgpu::ShaderSource::Wgsl(FOG.into()),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("fog"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("fog"),
            size: ((NX * NY + MOTES) * 16) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("fog"),
            layout: &layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: buffer.as_entire_binding(),
            }],
        });
        Self {
            module,
            layout,
            buffer,
            group,
            pipelines: Vec::new(),
            staged: Vec::with_capacity(NX * NY + MOTES),
        }
    }

    pub(crate) fn upload(&mut self, queue: &wgpu::Queue, sim: &Sim) {
        sim.write(&mut self.staged);
        queue.write_buffer(&self.buffer, 0, bytemuck::cast_slice(&self.staged));
    }

    pub(crate) fn pipeline(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) {
        if self.pipelines.iter().any(|(f, _)| *f == format) {
            return;
        }
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("fog"),
            bind_group_layouts: &[Some(&self.layout)],
            immediate_size: 80,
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
        let Some((_, pipeline)) = self.pipelines.iter().find(|(f, _)| *f == site.format) else {
            return;
        };
        let [x, y, w, h] = site.instance.rect;
        let [c0, c1, c2] = shown.ramp;
        let place: [f32; 20] = [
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
            shown.front,
            c1[0],
            c1[1],
            c1[2],
            shown.time,
            c2[0],
            c2[1],
            c2[2],
            site.scale,
        ];
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &self.group, &[]);
        pass.set_immediates(0, bytemuck::cast_slice(&place));
        pass.draw(0..4, 0..1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(sim: &mut Sim, seconds: f32) {
        let frames = (seconds / STEP).round() as usize;
        for _ in 0..frames {
            sim.advance(STEP);
        }
    }

    fn divergence(sim: &Sim) -> f32 {
        let mut worst: f32 = 0.0;
        for j in 0..NY {
            for i in 0..NX {
                worst = worst.max(sim.divergence(i, j).abs());
            }
        }
        worst
    }

    #[test]
    fn it_pours_from_empty_to_the_value_on_the_app_curve_and_stays() {
        let mut sim = Sim::new();
        assert_eq!(sim.front(), 0.0);
        let mut last = 0.0;
        for _ in 0..30 {
            sim.advance(STEP);
            assert!(sim.front() >= last, "the front went back");
            last = sim.front();
        }
        run(&mut sim, 1.0);
        assert!((sim.front() - 1.0).abs() < 1e-3);
    }

    #[test]
    fn no_fog_lies_ahead_of_the_front() {
        let mut sim = Sim::new();
        run(&mut sim, 0.15);
        let edge = sim.front() * NX as f32;
        assert!(edge > 2.0 && edge < NX as f32 - 10.0, "edge {edge}");
        for j in 0..NY {
            for i in (edge + 2.0) as usize..NX {
                assert_eq!(sim.d[at(i, j)], 0.0);
            }
        }
        let behind: f32 = (0..NY).map(|j| sim.d[at(1, j)]).sum();
        assert!(behind > 0.0, "nothing poured");
    }

    #[test]
    fn the_flow_it_keeps_neither_gathers_nor_thins_the_fog_much() {
        let mut sim = Sim::new();
        run(&mut sim, 2.0);
        sim.force(STEP, NX as f32, NX as f32);
        let stirred = divergence(&sim);
        sim.project();
        assert!(
            divergence(&sim) < stirred.max(1e-3) * 0.5,
            "projection left {} of {stirred}",
            divergence(&sim)
        );
    }

    #[test]
    fn it_stays_bounded_and_keeps_moving_however_long_it_runs() {
        let mut sim = Sim::new();
        run(&mut sim, 20.0);
        let a = sim.d.clone();
        for value in sim.d.iter().chain(&sim.u).chain(&sim.v) {
            assert!(value.is_finite());
        }
        assert!(sim.d.iter().all(|d| (0.0..=DENSEST).contains(d)));
        assert!(sim.u.iter().chain(&sim.v).all(|s| s.abs() <= FASTEST * 2.0));
        run(&mut sim, 0.5);
        let moved: f32 = a.iter().zip(&sim.d).map(|(a, b)| (a - b).abs()).sum();
        assert!(moved > 0.1, "the fog stopped");
    }

    #[test]
    fn a_long_frame_is_not_caught_up() {
        let mut slept = Sim::new();
        slept.advance(10.0);
        assert!(slept.time() <= 4.0 * STEP + 1e-6);
    }

    #[test]
    fn motes_stay_in_the_tube_and_behind_the_front() {
        let mut sim = Sim::new();
        for _ in 0..240 {
            sim.advance(STEP);
            let edge = sim.front() * NX as f32;
            for mote in &sim.motes {
                assert!((0.0..=NX as f32).contains(&mote.x));
                assert!((0.0..=NY as f32).contains(&mote.y));
                assert!(mote.life == 0.0 || mote.x <= edge + 1.0);
            }
        }
    }

    #[test]
    fn under_reduced_motion_it_is_full_and_still() {
        let mut sim = Sim::new();
        sim.still();
        assert_eq!(sim.front(), 1.0);
        assert!(sim.d.iter().all(|d| *d == BASE));
        let mut out = Vec::new();
        sim.write(&mut out);
        assert!(out[NX * NY..].iter().all(|mote| mote[2] == 0.0));
    }
}
