//! Depth of field: what the lens is not focused on, blurred by its aperture.
//!
//! Runs in the post chain before the meter and the glare, while the light is
//! still scene-linear, so a lamp out of focus is a bright disc and not a grey
//! one. Sizes are physical: the aperture is the lens's real focal length (its
//! sensor and the field of view) over its f-number, and a point's disc on the
//! picture is that aperture seen from the focus. So a phone keeps nearly all of
//! a stage sharp where a long lens on full frame does not.
//!
//! Half resolution gathers, in two layers: what is nearer than a pixel's own
//! surface spreads over it, and what is deeper never spreads over something
//! sharp.

use bytemuck::{Pod, Zeroable};

use crate::gpu::SCENE_FORMAT;
use crate::pass_profile::PassQueries;
use crate::scene_desc::{Focus, Look, Quality};

/// The widest disc drawn, its radius over the picture's height. A lens can
/// blur something in its face by more; nobody can tell.
const WIDEST: f32 = 0.04;
/// How fast autofocus closes on what it found, shares a second.
const PULL: f32 = 5.0;
/// Seconds until it is there.
pub(crate) const SETTLES_S: f32 = 4.0 / PULL;
/// Pixels a side of a tile, as `lens_blur.wgsl` has it.
const TILE: u32 = 16;
/// Levels of the half-resolution scene.
const LEVELS: u32 = 3;

/// The view a frame blurs.
pub(crate) struct View<'a> {
    pub look: &'a Look,
    pub quality: Quality,
    pub fov_y_deg: f32,
    pub depth: &'a wgpu::TextureView,
    /// The depth buffer's near and far planes, metres.
    pub planes: [f32; 2],
    /// Seconds since the last frame, or none when this is another picture and
    /// focus is found anew.
    pub since: Option<f32>,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Uniform {
    lens: [f32; 4],
    focus: [f32; 4],
}

impl Uniform {
    fn of(view: &View, height: u32) -> Self {
        let optics = view.look.optics.sanitized();
        let half_height = 0.5 * height as f32;
        let [near, far] = view.planes;
        Self {
            lens: [
                // Half the disc, at half resolution.
                0.25 * aperture_m(view.look, view.fov_y_deg) * half_height
                    / (0.5 * view.fov_y_deg.to_radians()).tan(),
                1.0 / far,
                1.0 / near - 1.0 / far,
                (WIDEST * half_height).min(TILE as f32 * 2.0),
            ],
            focus: [
                match optics.focus {
                    Focus::Manual => 1.0 / optics.focus_m,
                    Focus::Everything | Focus::Auto => -1.0,
                },
                view.since.map_or(1.0, |dt| 1.0 - (-PULL * dt).exp()),
                0.0,
                0.0,
            ],
        }
    }
}

/// The hole the light comes in by, metres across.
fn aperture_m(look: &Look, fov_y_deg: f32) -> f32 {
    let sensor = look.glare.unwrap_or_default().sensor();
    let focal_mm = 0.5 * sensor.height_mm / (0.5 * fov_y_deg.to_radians()).tan();
    1e-3 * focal_mm / look.optics.sanitized().f_stop
}

pub(crate) struct Pipelines {
    find: wgpu::ComputePipeline,
    half: wgpu::RenderPipeline,
    coarser: wgpu::RenderPipeline,
    tile: wgpu::RenderPipeline,
    around: wgpu::RenderPipeline,
    /// High, medium, low.
    gather: [wgpu::RenderPipeline; 3],
    join: wgpu::RenderPipeline,
    sampler: wgpu::Sampler,
}

impl Pipelines {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("lens-blur"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shaders/lens_blur.wgsl").into()),
        });
        let pass = |entry: &str, format: wgpu::TextureFormat, constants: &[(&str, f64)]| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(entry),
                layout: None,
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some("vs_main"),
                    buffers: &[],
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some(entry),
                    targets: &[Some(format.into())],
                    compilation_options: wgpu::PipelineCompilationOptions {
                        constants,
                        ..Default::default()
                    },
                }),
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            })
        };
        Self {
            find: device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("find_focus"),
                layout: None,
                module: &module,
                entry_point: Some("find_focus"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                cache: None,
            }),
            half: pass("fs_half", SCENE_FORMAT, &[]),
            coarser: pass("fs_coarser", SCENE_FORMAT, &[]),
            tile: pass("fs_tile", TILE_FORMAT, &[]),
            around: pass("fs_around", TILE_FORMAT, &[]),
            gather: [96.0, 64.0, 40.0]
                .map(|taps| pass("fs_gather", SCENE_FORMAT, &[("TAPS", taps)])),
            join: pass("fs_join", SCENE_FORMAT, &[]),
            sampler: device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("lens-blur"),
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                mipmap_filter: wgpu::MipmapFilterMode::Linear,
                ..Default::default()
            }),
        }
    }
}

const TILE_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::R16Float;

struct Targets {
    size: [u32; 2],
    /// The half-resolution scene, a level at a time and all together.
    levels: Vec<wgpu::TextureView>,
    half: wgpu::TextureView,
    tile: wgpu::TextureView,
    around: wgpu::TextureView,
    blurred: wgpu::TextureView,
    joined: wgpu::TextureView,
}

impl Targets {
    fn new(device: &wgpu::Device, size: [u32; 2]) -> Self {
        let texture = |label: &str, by: u32, format: wgpu::TextureFormat, levels: u32| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d {
                    width: size[0].div_ceil(by),
                    height: size[1].div_ceil(by),
                    depth_or_array_layers: 1,
                },
                mip_level_count: levels,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
        };
        let whole =
            |texture: wgpu::Texture| texture.create_view(&wgpu::TextureViewDescriptor::default());
        let largest = size[0].div_ceil(2).max(size[1].div_ceil(2));
        let half = texture(
            "lens-blur-half",
            2,
            SCENE_FORMAT,
            LEVELS.min(largest.ilog2() + 1),
        );
        Self {
            size,
            levels: (0..half.mip_level_count())
                .map(|level| {
                    half.create_view(&wgpu::TextureViewDescriptor {
                        base_mip_level: level,
                        mip_level_count: Some(1),
                        ..Default::default()
                    })
                })
                .collect(),
            half: whole(half),
            tile: whole(texture("lens-blur-tile", 2 * TILE, TILE_FORMAT, 1)),
            around: whole(texture("lens-blur-around", 2 * TILE, TILE_FORMAT, 1)),
            blurred: whole(texture("lens-blur-blurred", 2, SCENE_FORMAT, 1)),
            joined: whole(texture("lens-blur", 1, SCENE_FORMAT, 1)),
        }
    }
}

pub(crate) struct LensBlur {
    uniform: wgpu::Buffer,
    /// Where autofocus has got to. Kept through frames, as the exposure is.
    focus: wgpu::Buffer,
    targets: Option<Targets>,
}

impl LensBlur {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        let buffer = |label: &str, size: u64, usage: wgpu::BufferUsages| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size,
                usage,
                mapped_at_creation: false,
            })
        };
        Self {
            uniform: buffer(
                "lens-blur",
                std::mem::size_of::<Uniform>() as u64,
                wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            ),
            focus: buffer("lens-focus", 16, wgpu::BufferUsages::STORAGE),
            targets: None,
        }
    }

    /// `scene` as the lens sees it.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn encode(
        &mut self,
        pipelines: &Pipelines,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        pass_queries: &mut PassQueries<'_>,
        view: &View,
        scene: &wgpu::TextureView,
        size: [u32; 2],
    ) -> wgpu::TextureView {
        queue.write_buffer(
            &self.uniform,
            0,
            bytemuck::bytes_of(&Uniform::of(view, size[1])),
        );
        if self.targets.as_ref().is_none_or(|t| t.size != size) {
            self.targets = Some(Targets::new(device, size));
        }
        let targets = self.targets.as_ref().expect("just allocated");
        let bind = |layout: wgpu::BindGroupLayout, entries: &[(u32, wgpu::BindingResource)]| {
            let entries: Vec<_> = entries
                .iter()
                .map(|(binding, resource)| wgpu::BindGroupEntry {
                    binding: *binding,
                    resource: resource.clone(),
                })
                .collect();
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("lens-blur"),
                layout: &layout,
                entries: &entries,
            })
        };
        let texture = wgpu::BindingResource::TextureView;
        let uniform = (0, self.uniform.as_entire_binding());
        let focused = (2, self.focus.as_entire_binding());
        let depth = (3, texture(view.depth));
        let sampler = (8, wgpu::BindingResource::Sampler(&pipelines.sampler));

        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("lens-focus"),
                timestamp_writes: pass_queries.compute("lens-focus", None),
            });
            pass.set_pipeline(&pipelines.find);
            let entries = [
                uniform.clone(),
                (1, self.focus.as_entire_binding()),
                depth.clone(),
            ];
            pass.set_bind_group(
                0,
                &bind(pipelines.find.get_bind_group_layout(0), &entries),
                &[],
            );
            pass.dispatch_workgroups(1, 1, 1);
        }

        let mut draw = |name: &'static str,
                        pipeline: &wgpu::RenderPipeline,
                        entries: &[(u32, wgpu::BindingResource)],
                        into: &wgpu::TextureView| {
            let group = bind(pipeline.get_bind_group_layout(0), entries);
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some(name),
                color_attachments: &[Some(crate::post::attachment(into, true))],
                depth_stencil_attachment: None,
                timestamp_writes: pass_queries.render(name, None),
                ..Default::default()
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &group, &[]);
            pass.draw(0..3, 0..1);
        };
        let whole = (4, texture(scene));
        draw(
            "lens-half",
            &pipelines.half,
            &[
                uniform.clone(),
                focused.clone(),
                depth.clone(),
                whole.clone(),
            ],
            &targets.levels[0],
        );
        for pair in targets.levels.windows(2) {
            draw(
                "lens-half",
                &pipelines.coarser,
                &[(5, texture(&pair[0]))],
                &pair[1],
            );
        }
        draw(
            "lens-tiles",
            &pipelines.tile,
            &[(5, texture(&targets.half))],
            &targets.tile,
        );
        draw(
            "lens-tiles",
            &pipelines.around,
            &[(6, texture(&targets.tile))],
            &targets.around,
        );
        let taps = match view.quality {
            Quality::High => 0,
            Quality::Medium => 1,
            Quality::Low => 2,
        };
        draw(
            "lens-gather",
            &pipelines.gather[taps],
            &[
                (5, texture(&targets.half)),
                (6, texture(&targets.around)),
                sampler.clone(),
            ],
            &targets.blurred,
        );
        draw(
            "lens-join",
            &pipelines.join,
            &[
                uniform,
                focused,
                depth,
                whole,
                (7, texture(&targets.blurred)),
                sampler,
            ],
            &targets.joined,
        );
        targets.joined.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene_desc::{Lens, Optics};

    #[test]
    fn a_longer_wider_lens_on_a_bigger_sensor_has_a_bigger_hole() {
        let hole = |lens, focal_mm, f_stop| {
            let optics = Optics {
                focal_mm,
                f_stop,
                ..Optics::DEFAULT
            };
            let look = Look {
                glare: Some(lens),
                optics,
                ..Look::STAGE
            };
            aperture_m(&look, optics.fov_y_deg())
        };
        let (long, wide) = (
            hole(Lens::Cinema, 100.0, 2.0),
            hole(Lens::Cinema, 25.0, 2.0),
        );
        // On full frame the numbers on the barrel are the real ones.
        assert!((long - 0.05).abs() < 1e-4, "100 mm at f/2: {long} m");
        assert!(wide < long);
        assert!(hole(Lens::Cinema, 100.0, 4.0) < long);
        assert!(hole(Lens::Phone, 100.0, 2.0) < long);
    }
}
