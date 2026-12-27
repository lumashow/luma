//! Runs only when a frame's [`Look`] asks for more than the single composite
//! pass does ([`Look::needs_post`]). The composite pass then writes
//! scene-linear light into [`Post::scene_target`] instead of the output, and
//! this chain finishes the frame:
//!
//! 0. **Focus** (`lens_blur.rs`), when the look has one: what is out of focus
//!    is blurred before anything else reads the picture.
//! 1. **Metering** (`post_exposure.wgsl`), by [`Metering`]. A 128-bin
//!    log-luminance histogram of a quarter of the pixels, centre-weighted,
//!    joined to those of the last [`METER_S`] seconds: a show's flashes and
//!    blackouts are metered as the one scene they are. The mean of the band
//!    between two percentiles of what is lit sets the target exposure, so a
//!    dark room with a few beams is exposed for what is lit, and with
//!    nothing lit the exposure holds. The compensation is added after. It
//!    snaps on a standalone frame, so a capture is a function of its frame
//!    alone, and on a cut: another view, another hour, other house lights.
//!    - **Eye.** The target is clamped to [`crate::photometry::ADAPT_EV`]
//!      and goes [`crate::photometry::ADAPTATION`] of the way, so a brighter
//!      room is still a brighter picture, but all of the way past
//!      [`crate::photometry::DAYLIGHT_EV`], so daylight looks like day.
//!    - **Camera.** The target goes all the way, as far as the lens's
//!      aperture and the camera's shutter and sensitivity reach
//!      ([`crate::photometry::darkest_ev100`]).
//!    - **Manual.** A fixed exposure value; nothing is metered.
//! 2. **Glare** (`post_glare.wgsl`, `psf.rs`). All of the exposed frame's
//!    light, averaged into a padded FFT grid (1024 × 512 at High,
//!    512 × 256 at Low; the frame fills at most its top-left quarter), and
//!    convolved with the glare kernel by FFT: the whole frame at once, so an
//!    extended or oddly shaped bright area glares as its shape does
//!    (Ritschel et al. 2009), not as a sprite per lens. The kernel is the
//!    veil and diffraction pattern of the chosen [`Lens`], at its physical
//!    strength: there is no threshold and no gain, so a light glares as
//!    much as that lens makes it, and a dim one too little to see. Its
//!    spectrum is computed again only when the lens or the field of view
//!    changes.
//! 3. **Tonemap** (`post_tonemap.wgsl`). Exposure, the footage look's
//!    sensor noise, the tone curve, HDR expansion, then the glare added over
//!    the tone-mapped picture: it saturates at the display's white, so a
//!    white core stays white and the halo spreads over its surroundings.

use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Vec3};

use crate::gpu::{SCENE_FORMAT, UNCLEARED};
use crate::psf;
use crate::scene_desc::{Focus, Lens, Look, Metering, Quality};

const GLARE_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
/// The glare's FFT grid, texels across and down, by quality. The frame is
/// averaged into at most half of each side, so the kernel can reach across
/// the whole frame before the cyclic convolution folds it back. At High a
/// 16:9 frame is 455 × 256 texels, about 4 pixels each at 1080p: fine enough
/// for a scratch's streak, and 1024 complex texels is the most one row
/// transform holds in 16 KiB of workgroup memory.
const GRID_HIGH: [usize; 2] = [1024, 512];
const GRID_LOW: [usize; 2] = [512, 256];
/// Relative change in the grid's focal length or reach that rebuilds the
/// kernel.
const KERNEL_TOLERANCE: f32 = 0.01;
/// Bins plus the black slot, as `post_exposure.wgsl` lays them out.
const HISTOGRAM_SLOTS: u64 = 129;

/// The metered band: the lit pixels between these two percentiles. The
/// lower one ignores the dim majority of a dark room, the upper one the
/// lenses and beam cores.
const METER_LOW: f32 = 0.40;
const METER_HIGH: f32 = 0.95;
/// How long the meter remembers, seconds: past a bar's break before a drop,
/// short of a scene.
const METER_S: f32 = 4.0;
/// Stops per second of the exposure's approach to its target, per stop of
/// difference: opening up (a darker scene) and closing down (a brighter one).
/// What is too bright hides the show, and what is too dark is only dark.
const ADAPT_UP: f32 = 0.7;
const ADAPT_DOWN: f32 = 3.0;
/// Seconds until the exposure of a picture that holds still is there.
const EXPOSURE_SETTLES_S: f32 = 4.0 / ADAPT_UP;

/// How long a view that holds still ([`crate::frame::Frame::still`]) goes on
/// changing through `look`, seconds.
#[must_use]
pub fn settles_s(look: &Look) -> f32 {
    let exposure = match look.exposure.metering {
        Metering::Manual => 0.0,
        Metering::Eye | Metering::Camera => EXPOSURE_SETTLES_S,
    };
    let focus = match look.optics.focus {
        Focus::Auto => crate::lens_blur::SETTLES_S,
        Focus::Everything | Focus::Manual => 0.0,
    };
    exposure.max(focus)
}
/// A camera that moves further, metres, or turns further, in one frame has
/// cut to another view.
const CUT_M: f32 = 3.0;
const CUT_COS: f32 = 0.7;
/// Bytes of the exposure state: `Exposed` in `post_exposure.wgsl`.
const STATE_SIZE: u64 = 16;
/// Bytes of it that say what the exposure is: `Exposed::now`.
pub(crate) const EXPOSURE_READBACK: u64 = 16;

/// The exposure in `Exposed::now` as it was read back, in stops, once a frame
/// has set one.
pub(crate) fn exposure_read_back(now: &[u8]) -> Option<f32> {
    let now: [f32; 4] = bytemuck::pod_read_unaligned(now);
    (now[2] > 0.5).then_some(now[0])
}
/// Longest step one adaptation takes. A viewport that sat idle for a minute
/// does not jump on its next frame.
const MAX_ADAPT_STEP_S: f32 = 0.1;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct MeterUniform {
    exposure: [f32; 4],
    adapt: [f32; 4],
    meter: [f32; 4],
    eye: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct FftUniform {
    region: [u32; 4],
    scene: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct TonemapUniform {
    params: [f32; 4],
    sensor: [f32; 4],
    glare: [f32; 4],
    /// xyz: toward the sun in camera space (x right, y up, z forward),
    /// w: how much of the glare of the light the frame holds the tonemap
    /// draws (0 while the frame holds the sun).
    sun: [f32; 4],
    /// rgb: the share of the sun's light its disc loses to
    /// [`crate::gpu::SCENE_MAX`], whose glare the tonemap draws wherever the
    /// clipped disc shows. w unused.
    sun_clipped: [f32; 4],
    /// xy: the sun's centre, z: its radius, in the frame's uv (z by height),
    /// w: 1 while it is in front of the camera.
    sun_disc: [f32; 4],
    /// rgb: the sun's light times the veil's scale, in exposed light ·
    /// square degrees. w: focal length, output pixels.
    sun_veil: [f32; 4],
    /// xy: the sun's centre, output pixels. z: output pixels per glare texel.
    /// w: half the spread of the sun's disc on the glare grid, texels.
    sun_at: [f32; 4],
    /// rgb: the sun's light as the glare grid would hold it, summed over its
    /// texels. w: 0 when the sun has no place on the grid.
    sun_source: [f32; 4],
    /// xy: the glare grid, texels. zw: how far its kernel reaches, texels.
    kernel: [f32; 4],
}

/// The sensor noise's seed for the frame at `time`: a new grain every frame,
/// and the same grain for the same frame on every run. Below 2^24, so the
/// uniform's `f32` holds it exactly.
fn noise_seed(time: f32) -> f32 {
    let mut x = time.to_bits();
    x ^= x >> 16;
    x = x.wrapping_mul(0x7feb_352d);
    x ^= x >> 15;
    (x & 0x00ff_ffff) as f32
}

pub(crate) struct PostFrame {
    pub look: Look,
    pub quality: Quality,
    pub view_proj: Mat4,
    pub eye: Vec3,
    pub fov_y_deg: f32,
    pub width: u32,
    pub height: u32,
    /// Display headroom; 1 in SDR.
    pub headroom: f32,
    /// Slot of the tonemap pipeline for the output's format
    /// (`Channels::index`).
    pub output: usize,
    /// Whether the exposure adapts from the previous frame's. A standalone
    /// capture snaps.
    pub temporal: bool,
    /// [`crate::frame::Frame::still`].
    pub still: bool,
    /// The frame's clock, in seconds. The exposure adapts over its steps, so
    /// a file rendered faster than real time adapts as the viewport does.
    pub time: f32,
    /// Direction toward the sun and its disc's light (radiance × solid
    /// angle), when the sky draws one.
    pub sun: Option<(Vec3, Vec3)>,
    /// The room's own light, which no show plays: the house lights.
    pub room: Vec3,
    /// How deep each pixel's surface is, and the planes it is measured
    /// between, metres.
    pub depth: wgpu::TextureView,
    pub planes: [f32; 2],
}

/// What a live view shows. When it changes, or jumps, the picture is a cut to
/// another one, and the exposure starts over as a camera's would.
#[derive(Clone, Copy, PartialEq)]
struct Shot {
    metering: Metering,
    sun: Option<Vec3>,
    room: Vec3,
    eye: Vec3,
    forward: Vec3,
}

impl Shot {
    fn of(frame: &PostFrame) -> Self {
        let inverse = frame.view_proj.inverse();
        Self {
            metering: frame.look.exposure.metering,
            sun: frame.sun.map(|(direction, _)| direction),
            room: frame.room,
            eye: frame.eye,
            forward: (inverse.project_point3(Vec3::new(0.0, 0.0, 0.5)) - frame.eye)
                .normalize_or_zero(),
        }
    }

    fn cut_from(&self, last: &Self) -> bool {
        self.metering != last.metering
            || self.sun != last.sun
            || self.room != last.room
            || self.eye.distance(last.eye) > CUT_M
            || self.forward.dot(last.forward) < CUT_COS
    }
}

/// The sensor behind `look`'s lens, as `Tonemap::sensor` reads it, in a picture
/// of `pixels`.
fn sensor(look: &Look, pixels: f32) -> [f32; 4] {
    if !look.footage.enabled {
        return [0.0; 4];
    }
    /// Electrons a square micrometre holds before it clips at base
    /// sensitivity: 50,000 in a full-frame camera's 6 µm photosite.
    const FULL_WELL: f32 = 1_390.0;
    /// Middle grey's share of that, by the way sensitivity is defined (ISO
    /// 12232): 10 of 78 lux seconds over the ISO.
    const GREY: f32 = 10.0 / 78.0;
    /// Electrons a photosite is read out wrong by.
    const READ: f32 = 2.0;
    let sensor = look.glare.unwrap_or_default().sensor();
    let area = sensor.width_mm * sensor.height_mm * 1e6 / pixels;
    [
        look.footage.sanitized().noise,
        crate::photometry::sensitivity_per_exposure(look.optics.sanitized().f_stop),
        area * FULL_WELL * GREY / crate::photometry::MIDDLE_GREY,
        READ * (sensor.photosites / pixels).sqrt(),
    ]
}

struct Fft {
    grid: [usize; 2],
    rows_forward: wgpu::ComputePipeline,
    rows_kernel: wgpu::ComputePipeline,
    columns_forward: wgpu::ComputePipeline,
    columns_convolve: wgpu::ComputePipeline,
    rows_inverse: wgpu::ComputePipeline,
}

impl Fft {
    /// Spectrum columns: the non-negative frequencies of a row.
    fn half(&self) -> u32 {
        (self.grid[0] / 2 + 1) as u32
    }

    /// Bytes of one spectrum: three planes of complex f32.
    fn spectrum_bytes(&self) -> u64 {
        3 * u64::from(self.half()) * self.grid[1] as u64 * 8
    }
}

pub(crate) struct Pipelines {
    lens_blur: crate::lens_blur::Pipelines,
    exposure_layout: wgpu::BindGroupLayout,
    histogram: wgpu::ComputePipeline,
    adapt: wgpu::ComputePipeline,
    fft_layout: wgpu::BindGroupLayout,
    /// High, then Low.
    fft: [Fft; 2],
    /// The apertures' diffraction patterns, baked once on a thread of their
    /// own (about 85 ms on 32 cores, 190 ms on 4) and waited for by the first
    /// frame with glare.
    patterns: std::sync::OnceLock<psf::Patterns>,
    baking: std::sync::Mutex<Option<std::thread::JoinHandle<psf::Patterns>>>,
    tonemap_layout: wgpu::BindGroupLayout,
    tonemap: Vec<wgpu::RenderPipeline>,
    sampler: wgpu::Sampler,
    /// Bound in place of the glare when there is none.
    no_glare: wgpu::TextureView,
    /// Bound in place of the kernel's texels when there is no glare.
    no_kernel: wgpu::Buffer,
}

fn entry(
    binding: u32,
    visibility: wgpu::ShaderStages,
    ty: wgpu::BindingType,
) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty,
        count: None,
    }
}

fn uniform() -> wgpu::BindingType {
    wgpu::BindingType::Buffer {
        ty: wgpu::BufferBindingType::Uniform,
        has_dynamic_offset: false,
        min_binding_size: None,
    }
}

fn storage(read_only: bool) -> wgpu::BindingType {
    wgpu::BindingType::Buffer {
        ty: wgpu::BufferBindingType::Storage { read_only },
        has_dynamic_offset: false,
        min_binding_size: None,
    }
}

fn texture(filterable: bool) -> wgpu::BindingType {
    wgpu::BindingType::Texture {
        sample_type: wgpu::TextureSampleType::Float { filterable },
        view_dimension: wgpu::TextureViewDimension::D2,
        multisampled: false,
    }
}

fn sampler() -> wgpu::BindingType {
    wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering)
}

fn module(device: &wgpu::Device, label: &str, source: String) -> wgpu::ShaderModule {
    device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some(label),
        source: wgpu::ShaderSource::Wgsl(source.into()),
    })
}

impl Pipelines {
    /// `output_formats` are the output targets the tonemap writes, in
    /// `Channels::index` order, each with its `Channels::display_constants`.
    pub(crate) fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        output_formats: &[(wgpu::TextureFormat, &[(&str, f64)])],
    ) -> Self {
        let fragment = wgpu::ShaderStages::FRAGMENT;
        let compute = wgpu::ShaderStages::COMPUTE;
        let tone = include_str!("shaders/tone.wgsl");

        let exposure_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("post-exposure"),
            entries: &[
                entry(0, compute, uniform()),
                entry(1, compute, texture(false)),
                entry(2, compute, storage(false)),
                entry(3, compute, storage(false)),
                entry(4, compute, storage(false)),
            ],
        });
        let compute_pipeline = |label: &str,
                                layout: &wgpu::BindGroupLayout,
                                module: &wgpu::ShaderModule,
                                entry_point: &str| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(label),
                layout: Some(
                    &device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                        label: Some(label),
                        bind_group_layouts: &[Some(layout)],
                        immediate_size: 0,
                    }),
                ),
                module,
                entry_point: Some(entry_point),
                compilation_options: UNCLEARED,
                cache: None,
            })
        };
        let exposure_module = module(
            device,
            "post-exposure",
            include_str!("shaders/post_exposure.wgsl").to_owned(),
        );
        let histogram = compute_pipeline(
            "post-histogram",
            &exposure_layout,
            &exposure_module,
            "histogram_main",
        );
        let adapt = compute_pipeline(
            "post-adapt",
            &exposure_layout,
            &exposure_module,
            "adapt_main",
        );

        let render_pipeline = |label: &str,
                               layout: &wgpu::BindGroupLayout,
                               module: &wgpu::ShaderModule,
                               format: wgpu::TextureFormat,
                               blend: Option<wgpu::BlendState>,
                               constants: &[(&str, f64)]| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(
                    &device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                        label: Some(label),
                        bind_group_layouts: &[Some(layout)],
                        immediate_size: 0,
                    }),
                ),
                vertex: wgpu::VertexState {
                    module,
                    entry_point: Some("vs_main"),
                    buffers: &[],
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module,
                    entry_point: Some("fs_main"),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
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

        let fft_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("post-glare"),
            entries: &[
                entry(0, compute, uniform()),
                entry(1, compute, texture(false)),
                entry(2, compute, storage(true)),
                entry(3, compute, storage(false)),
                entry(4, compute, storage(false)),
                entry(5, compute, storage(true)),
                entry(
                    6,
                    compute,
                    wgpu::BindingType::StorageTexture {
                        access: wgpu::StorageTextureAccess::WriteOnly,
                        format: GLARE_FORMAT,
                        view_dimension: wgpu::TextureViewDimension::D2,
                    },
                ),
            ],
        });
        let fft = [GRID_HIGH, GRID_LOW].map(|grid| {
            let module = module(
                device,
                "post-glare",
                format!(
                    "const ROW: u32 = {}u;\nconst COL: u32 = {}u;\n{tone}{}",
                    grid[0],
                    grid[1],
                    include_str!("shaders/post_glare.wgsl")
                ),
            );
            let pipeline = |label: &str, entry_point: &str| {
                compute_pipeline(label, &fft_layout, &module, entry_point)
            };
            Fft {
                grid,
                rows_forward: pipeline("post-glare-rows", "rows_forward"),
                rows_kernel: pipeline("post-glare-kernel-rows", "rows_kernel"),
                columns_forward: pipeline("post-glare-kernel-columns", "columns_forward"),
                columns_convolve: pipeline("post-glare-columns", "columns_convolve"),
                rows_inverse: pipeline("post-glare-inverse", "rows_inverse"),
            }
        });
        let baking = std::thread::Builder::new()
            .name("glare-patterns".into())
            .spawn(psf::Patterns::bake)
            .ok();

        let tonemap_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("post-tonemap"),
            entries: &[
                entry(0, fragment, uniform()),
                entry(1, fragment, texture(false)),
                entry(2, fragment, texture(true)),
                entry(3, fragment, sampler()),
                entry(4, fragment, storage(true)),
                entry(5, fragment, storage(true)),
            ],
        });
        let tonemap_module = module(
            device,
            "post-tonemap",
            format!(
                "{}{tone}{}",
                crate::gpu::scene_max_wgsl(),
                include_str!("shaders/post_tonemap.wgsl")
            ),
        );
        let tonemap = output_formats
            .iter()
            .map(|&(format, constants)| {
                render_pipeline(
                    "post-tonemap",
                    &tonemap_layout,
                    &tonemap_module,
                    format,
                    None,
                    constants,
                )
            })
            .collect();

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("post-linear-clamp"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let no_glare = {
            use wgpu::util::DeviceExt;
            device
                .create_texture_with_data(
                    queue,
                    &wgpu::TextureDescriptor {
                        label: Some("post-no-glare"),
                        size: wgpu::Extent3d {
                            width: 1,
                            height: 1,
                            depth_or_array_layers: 1,
                        },
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format: GLARE_FORMAT,
                        usage: wgpu::TextureUsages::TEXTURE_BINDING,
                        view_formats: &[],
                    },
                    wgpu::util::TextureDataOrder::LayerMajor,
                    &[0; 8],
                )
                .create_view(&wgpu::TextureViewDescriptor::default())
        };
        let no_kernel = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("post-no-kernel"),
            size: 16,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });

        Self {
            lens_blur: crate::lens_blur::Pipelines::new(device),
            exposure_layout,
            histogram,
            adapt,
            fft_layout,
            fft,
            patterns: std::sync::OnceLock::new(),
            baking: std::sync::Mutex::new(baking),
            tonemap_layout,
            tonemap,
            sampler,
            no_glare,
            no_kernel,
        }
    }
}

impl Pipelines {
    fn patterns(&self) -> &psf::Patterns {
        self.patterns.get_or_init(|| {
            let baking = self.baking.lock().map(|mut b| b.take()).ok().flatten();
            baking
                .and_then(|handle| handle.join().ok())
                .unwrap_or_else(psf::Patterns::bake)
        })
    }
}

// What glares (`hot` in `post_glare.wgsl`). A camera's lens spreads all the
// light through it, and the footage holds that. An eye's glare is the
// viewer's own, and the viewer's eye already spreads what the screen shows:
// what is left to add is the glare of the light the screen does not show,
// the scene's light less the tone curve's answer for it. That grows
// smoothly through the curve's shoulder, with no edge for a beam whose
// brightness wavers along its length to flicker across.

/// What the glare kernel was built for; a different key builds it again.
#[derive(Clone, Copy, PartialEq)]
struct KernelKey {
    lens: Lens,
    focal: f32,
    reach: [f32; 2],
}

impl KernelKey {
    /// Whether a kernel built for `self` serves `other`. The frame's shape
    /// moves the focal length and the reach a little on every resize; a
    /// percent is invisible, and rebuilding costs 15–30 ms of CPU.
    fn matches(&self, other: &Self) -> bool {
        let near = |a: f32, b: f32| (a / b - 1.0).abs() < KERNEL_TOLERANCE;
        self.lens == other.lens
            && near(self.focal, other.focal)
            && near(self.reach[0], other.reach[0])
            && near(self.reach[1], other.reach[1])
    }
}

struct Glare {
    fft: usize,
    /// The frame's extent in grid texels, rounded up.
    region: [u32; 2],
    /// Frame pixels per grid texel.
    scale: f32,
    /// The convolved glare, `region` texels.
    texture: wgpu::TextureView,
    spectrum: wgpu::Buffer,
    /// The kernel's spectrum, which the frame's is multiplied by.
    kernel: wgpu::Buffer,
    /// The kernel itself, which the tonemap reads for a sun off the frame.
    kernel_texels: wgpu::Buffer,
    built: Option<KernelKey>,
}

impl Glare {
    fn new(device: &wgpu::Device, fft: &Fft, index: usize, size: [u32; 2]) -> Self {
        let [gw, gh] = fft.grid;
        // At most half the grid each way, and never finer than the frame.
        let scale = (size[0] as f32 / (gw / 2) as f32)
            .max(size[1] as f32 / (gh / 2) as f32)
            .max(1.0);
        let region = [
            ((size[0] as f32 / scale).ceil() as u32).clamp(1, gw as u32 / 2),
            ((size[1] as f32 / scale).ceil() as u32).clamp(1, gh as u32 / 2),
        ];
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("post-glare"),
            size: wgpu::Extent3d {
                width: region[0],
                height: region[1],
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: GLARE_FORMAT,
            usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let buffer = |label: &str| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: fft.spectrum_bytes(),
                usage: wgpu::BufferUsages::STORAGE,
                mapped_at_creation: false,
            })
        };
        Self {
            fft: index,
            region,
            scale,
            texture: texture.create_view(&wgpu::TextureViewDescriptor::default()),
            spectrum: buffer("post-glare-spectrum"),
            kernel: buffer("post-glare-kernel"),
            kernel_texels: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("post-glare-kernel-texels"),
                size: (gw * gh * std::mem::size_of::<[f32; 4]>()) as u64,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            built: None,
        }
    }
}

struct Targets {
    size: [u32; 2],
    scene: wgpu::TextureView,
    /// Allocated on the first frame with glare.
    glare: Option<Glare>,
}

pub(crate) struct Post {
    targets: Option<Targets>,
    lens_blur: crate::lens_blur::LensBlur,
    histogram: wgpu::Buffer,
    remembered: wgpu::Buffer,
    state: wgpu::Buffer,
    meter: wgpu::Buffer,
    fft: wgpu::Buffer,
    tonemap: wgpu::Buffer,
    /// The clock of the last metered frame.
    last_adapt: Option<f32>,
    last_shot: Option<Shot>,
}

impl Post {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        let buffer = |label: &str, size: u64, usage: wgpu::BufferUsages| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size,
                usage: usage | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        Self {
            targets: None,
            lens_blur: crate::lens_blur::LensBlur::new(device),
            histogram: buffer(
                "post-histogram",
                HISTOGRAM_SLOTS * 4,
                wgpu::BufferUsages::STORAGE,
            ),
            remembered: buffer(
                "post-remembered",
                HISTOGRAM_SLOTS * 4,
                wgpu::BufferUsages::STORAGE,
            ),
            state: buffer(
                "post-exposure-state",
                STATE_SIZE,
                wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            ),
            meter: buffer(
                "post-meter",
                std::mem::size_of::<MeterUniform>() as u64,
                wgpu::BufferUsages::UNIFORM,
            ),
            fft: buffer(
                "post-glare",
                std::mem::size_of::<FftUniform>() as u64,
                wgpu::BufferUsages::UNIFORM,
            ),
            tonemap: buffer(
                "post-tonemap",
                std::mem::size_of::<TonemapUniform>() as u64,
                wgpu::BufferUsages::UNIFORM,
            ),
            last_adapt: None,
            last_shot: None,
        }
    }

    /// The buffer the exposure lives in, `Exposed::now` first.
    pub(crate) fn exposure_state(&self) -> wgpu::Buffer {
        self.state.clone()
    }

    /// The exposure the last post-chain frame used and the one it was
    /// adapting toward, in stops. Blocks on the GPU; for tests and tools.
    pub(crate) fn read_exposure(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
    ) -> anyhow::Result<[f32; 2]> {
        let staging = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("post-exposure-readback"),
            size: 16,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        encoder.copy_buffer_to_buffer(&self.state, 0, &staging, 0, 16);
        queue.submit([encoder.finish()]);
        let (tx, rx) = std::sync::mpsc::channel();
        staging
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                let _ = tx.send(result);
            });
        device.poll(wgpu::PollType::wait_indefinitely())?;
        rx.recv()??;
        let view = staging.slice(..).get_mapped_range()?;
        let state: [f32; 4] = bytemuck::cast_slice::<u8, f32>(&view)[..4]
            .try_into()
            .expect("four floats");
        Ok([state[0], state[1]])
    }

    pub(crate) fn scene_target(
        &mut self,
        device: &wgpu::Device,
        memory: &mut crate::gpu::target_memory::TargetMemory,
        width: u32,
        height: u32,
    ) -> wgpu::TextureView {
        let size = [width.max(1), height.max(1)];
        if self.targets.as_ref().is_none_or(|t| t.size != size) {
            let texture = memory.texture(
                device,
                &wgpu::TextureDescriptor {
                    label: Some("post-scene"),
                    size: wgpu::Extent3d {
                        width: size[0],
                        height: size[1],
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: SCENE_FORMAT,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                        | wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                },
            );
            self.targets = Some(Targets {
                size,
                scene: texture.create_view(&wgpu::TextureViewDescriptor::default()),
                glare: None,
            });
        }
        self.targets.as_ref().expect("just allocated").scene.clone()
    }

    /// Encode the chain after the composite pass has filled
    /// [`Self::scene_target`]. `last` carries the frame's final timestamp:
    /// the tonemap pass is now the sink every other pass feeds.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn encode<'q>(
        &mut self,
        pipelines: &Pipelines,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        frame: &PostFrame,
        output: &wgpu::TextureView,
        pass_queries: &mut crate::pass_profile::PassQueries<'q>,
        last: Option<wgpu::RenderPassTimestampWrites<'q>>,
    ) {
        let look = frame.look;
        let glare_on = look.glare.is_some();

        let targets = self
            .targets
            .as_mut()
            .expect("scene_target allocates the targets first");
        let metering = look.exposure.metering;
        let auto = metering != Metering::Manual;
        let shot = Shot::of(frame);
        let snap = !frame.temporal || self.last_shot.is_none_or(|last| shot.cut_from(&last));
        self.last_shot = Some(shot);
        let (range, share, daylight) = match metering {
            Metering::Camera => (
                (
                    crate::photometry::stops_for_ev100(*crate::scene_desc::Exposure::EV100.end()),
                    crate::photometry::stops_for_ev100(crate::photometry::darkest_ev100(
                        look.optics.sanitized().f_stop,
                    )),
                ),
                1.0,
                f32::NEG_INFINITY,
            ),
            _ => (
                (
                    *crate::photometry::ADAPT_EV.start(),
                    *crate::photometry::ADAPT_EV.end(),
                ),
                crate::photometry::ADAPTATION,
                crate::photometry::DAYLIGHT_EV,
            ),
        };
        let dt = self.last_adapt.map_or(0.0, |last| {
            (frame.time - last).max(0.0).min(MAX_ADAPT_STEP_S)
        });
        self.last_adapt = Some(frame.time);
        let scene = if look.optics.focus == Focus::Everything {
            targets.scene.clone()
        } else {
            self.lens_blur.encode(
                &pipelines.lens_blur,
                device,
                queue,
                encoder,
                pass_queries,
                &crate::lens_blur::View {
                    look: &look,
                    quality: frame.quality,
                    fov_y_deg: frame.fov_y_deg,
                    depth: &frame.depth,
                    planes: frame.planes,
                    since: (!snap).then_some(dt),
                },
                &targets.scene,
                targets.size,
            )
        };
        queue.write_buffer(
            &self.meter,
            0,
            bytemuck::bytes_of(&MeterUniform {
                exposure: [
                    f32::from(u8::from(auto)),
                    if auto {
                        look.exposure.compensation
                    } else {
                        look.exposure.fixed()
                    },
                    range.0,
                    range.1,
                ],
                adapt: [dt, f32::from(u8::from(snap)), ADAPT_UP, ADAPT_DOWN],
                // A reflected meter puts the luminance it reads on middle
                // grey (ISO 2720), the same grey the incident reading for 0
                // EV does (`photometry.rs`); the band is what it reads.
                meter: [
                    METER_LOW,
                    METER_HIGH,
                    crate::photometry::MIDDLE_GREY.log2(),
                    METER_S,
                ],
                eye: [share, daylight, f32::from(u8::from(frame.still)), 0.0],
            }),
        );
        let exposure_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("post-exposure"),
            layout: &pipelines.exposure_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.meter.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&scene),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: self.histogram.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: self.state.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: self.remembered.as_entire_binding(),
                },
            ],
        });
        if auto {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("post-histogram"),
                timestamp_writes: pass_queries.compute("post-histogram", None),
            });
            pass.set_pipeline(&pipelines.histogram);
            pass.set_bind_group(0, &exposure_bind, &[]);
            let blocks = [frame.width.div_ceil(2), frame.height.div_ceil(2)];
            pass.dispatch_workgroups(blocks[0].div_ceil(16), blocks[1].div_ceil(16), 1);
        }
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("post-adapt"),
                timestamp_writes: pass_queries.compute("post-adapt", None),
            });
            pass.set_pipeline(&pipelines.adapt);
            pass.set_bind_group(0, &exposure_bind, &[]);
            pass.dispatch_workgroups(1, 1, 1);
        }

        let index = crate::quality::QualityBudget::of(frame.quality).glare_fft;
        let fft = &pipelines.fft[index];
        if glare_on && targets.glare.as_ref().is_none_or(|g| g.fft != index) {
            targets.glare = Some(Glare::new(device, fft, index, targets.size));
        }
        let glare = targets.glare.as_mut().filter(|_| glare_on);
        let mut uv_scale = [1.0f32; 2];
        let mut texel_px = 1.0f32;
        let mut kernel_grid = None;
        if let Some(glare) = glare {
            texel_px = glare.scale;
            let frame_texels = [
                targets.size[0] as f32 / glare.scale,
                targets.size[1] as f32 / glare.scale,
            ];
            uv_scale = [
                frame_texels[0] / glare.region[0] as f32,
                frame_texels[1] / glare.region[1] as f32,
            ];
            queue.write_buffer(
                &self.fft,
                0,
                bytemuck::bytes_of(&FftUniform {
                    region: [glare.region[0], glare.region[1], 0, 0],
                    scene: [
                        glare.scale,
                        f32::from(u8::from(look.glare == Some(Lens::Eye))),
                        look.tone.shader_code() as f32,
                        frame.headroom.max(1.0),
                    ],
                }),
            );
            let bind = |kernel_texels: &wgpu::Buffer| {
                device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("post-glare"),
                    layout: &pipelines.fft_layout,
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: self.fft.as_entire_binding(),
                        },
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: wgpu::BindingResource::TextureView(&scene),
                        },
                        wgpu::BindGroupEntry {
                            binding: 2,
                            resource: self.state.as_entire_binding(),
                        },
                        wgpu::BindGroupEntry {
                            binding: 3,
                            resource: glare.spectrum.as_entire_binding(),
                        },
                        wgpu::BindGroupEntry {
                            binding: 4,
                            resource: glare.kernel.as_entire_binding(),
                        },
                        wgpu::BindGroupEntry {
                            binding: 5,
                            resource: kernel_texels.as_entire_binding(),
                        },
                        wgpu::BindGroupEntry {
                            binding: 6,
                            resource: wgpu::BindingResource::TextureView(&glare.texture),
                        },
                    ],
                })
            };

            // The kernel's spectrum, when the lens or the field of view has
            // changed.
            let grid = psf::Grid {
                width: fft.grid[0],
                height: fft.grid[1],
                focal: frame_texels[1] * 0.5 / (frame.fov_y_deg.to_radians() * 0.5).tan(),
                reach: [
                    fft.grid[0] as f32 - frame_texels[0] - 1.0,
                    fft.grid[1] as f32 - frame_texels[1] - 1.0,
                ],
            };
            let key = KernelKey {
                lens: look.glare.unwrap_or_default(),
                focal: grid.focal,
                reach: grid.reach,
            };
            kernel_grid = Some(grid);
            if glare.built.is_none_or(|built| !built.matches(&key)) {
                let texels = psf::kernel(key.lens, &grid, pipelines.patterns());
                queue.write_buffer(&glare.kernel_texels, 0, bytemuck::cast_slice(&texels));
                let bind = bind(&glare.kernel_texels);
                let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                    label: Some("post-glare-kernel"),
                    timestamp_writes: pass_queries.compute("post-glare-kernel", None),
                });
                pass.set_bind_group(0, &bind, &[]);
                pass.set_pipeline(&fft.rows_kernel);
                pass.dispatch_workgroups(fft.grid[1] as u32, 1, 1);
                pass.set_pipeline(&fft.columns_forward);
                pass.dispatch_workgroups(fft.half(), 1, 1);
                glare.built = Some(key);
            }

            let bind = bind(&pipelines.no_kernel);
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("post-glare"),
                timestamp_writes: pass_queries.compute("post-glare", None),
            });
            pass.set_bind_group(0, &bind, &[]);
            pass.set_pipeline(&fft.rows_forward);
            pass.dispatch_workgroups(glare.region[1], 1, 1);
            pass.set_pipeline(&fft.columns_convolve);
            pass.dispatch_workgroups(fft.half(), 1, 1);
            pass.set_pipeline(&fft.rows_inverse);
            pass.dispatch_workgroups(glare.region[1], 1, 1);
        }

        let sun = if glare_on {
            sun_glare(frame, texel_px, kernel_grid.as_ref())
        } else {
            SunGlare::default()
        };
        queue.write_buffer(
            &self.tonemap,
            0,
            bytemuck::bytes_of(&TonemapUniform {
                params: [
                    look.tone.shader_code() as f32,
                    // The kernel holds the light the lens really spreads.
                    f32::from(u8::from(glare_on)),
                    0.0,
                    frame.headroom,
                ],
                sensor: sensor(&look, (frame.width * frame.height) as f32),
                glare: [uv_scale[0], uv_scale[1], noise_seed(frame.time), 0.0],
                sun: sun.sun,
                sun_veil: sun.veil,
                sun_clipped: sun.clipped,
                sun_disc: sun.disc,
                sun_at: sun.at,
                sun_source: sun.source,
                kernel: sun.kernel,
            }),
        );
        let glare = targets.glare.as_ref().filter(|_| glare_on);
        let glare_view = glare.map_or(&pipelines.no_glare, |g| &g.texture);
        let kernel_texels = glare.map_or(&pipelines.no_kernel, |g| &g.kernel_texels);
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("post-tonemap"),
            layout: &pipelines.tonemap_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.tonemap.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&scene),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(glare_view),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::Sampler(&pipelines.sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: self.state.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: kernel_texels.as_entire_binding(),
                },
            ],
        });
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("post-tonemap"),
            color_attachments: &[Some(attachment(output, true))],
            depth_stencil_attachment: None,
            timestamp_writes: pass_queries.render("post-tonemap", last),
            ..Default::default()
        });
        pass.set_pipeline(&pipelines.tonemap[frame.output]);
        pass.set_bind_group(0, &bind, &[]);
        pass.draw(0..3, 0..1);
    }
}

pub(crate) fn attachment(
    view: &wgpu::TextureView,
    clear: bool,
) -> wgpu::RenderPassColorAttachment<'_> {
    wgpu::RenderPassColorAttachment {
        view,
        resolve_target: None,
        depth_slice: None,
        ops: wgpu::Operations {
            load: if clear {
                wgpu::LoadOp::Clear(wgpu::Color::BLACK)
            } else {
                wgpu::LoadOp::Load
            },
            store: wgpu::StoreOp::Store,
        },
    }
}

/// The tonemap's uniforms for a sun off the frame, as [`TonemapUniform`]
/// lays them out. All zero is no sun.
#[derive(Default)]
struct SunGlare {
    sun: [f32; 4],
    veil: [f32; 4],
    clipped: [f32; 4],
    disc: [f32; 4],
    at: [f32; 4],
    source: [f32; 4],
    kernel: [f32; 4],
}

/// The convolution only sees light in the frame, so a sun just past its
/// edge would take all its glare with it; a real lens is still lit by it.
/// Nor does the frame hold a bright sun's disc whole: it is clipped to
/// [`crate::gpu::SCENE_MAX`], and the rest of its light is not there to
/// glare. The tonemap draws the rest from the sun's place on `grid`, the
/// glare's own: the kernel the convolution would have spread it by, rays and
/// all, as far as that reaches, and the veil alone past it. The clipped
/// part it draws always; the part the frame holds it fades in over a few
/// glare texels as the disc leaves the frame, as the convolution's own copy
/// fades out.
fn sun_glare(frame: &PostFrame, texel_px: f32, grid: Option<&psf::Grid>) -> SunGlare {
    let Some((direction, light)) = frame.sun else {
        return SunGlare::default();
    };
    let inverse = frame.view_proj.inverse();
    let at = |x: f32, y: f32| inverse.project_point3(Vec3::new(x, y, 1.0));
    let centre = at(0.0, 0.0);
    let forward = (centre - frame.eye).normalize();
    let right = (at(1.0, 0.0) - centre).normalize();
    let up = (at(0.0, 1.0) - centre).normalize();
    let s = direction.normalize();
    let camera = Vec3::new(s.dot(right), s.dot(up), s.dot(forward));
    let (w, h) = (frame.width as f32, frame.height as f32);
    let focal = h * 0.5 / (frame.fov_y_deg.to_radians() * 0.5).tan();
    // The sun's centre in the frame's plane, pixels, while it is in front.
    let place = (camera.z > 1e-2).then(|| {
        [
            w * 0.5 + focal * camera.x / camera.z,
            h * 0.5 - focal * camera.y / camera.z,
        ]
    });
    // Signed distance of the sun's centre inside the frame, pixels.
    let inside = place.map_or(-f32::INFINITY, |[x, y]| x.min(w - x).min(y).min(h - y));
    // Two glare texels.
    let margin = 2.0 * texel_px;
    let off = 1.0 - ((inside + margin) / (2.0 * margin)).clamp(0.0, 1.0);
    // The share of its light the disc loses to the clip, as if it were
    // uniform over its solid angle.
    let held = crate::gpu::SCENE_MAX
        * std::f32::consts::PI
        * crate::atmosphere::SUN_ANGULAR_RADIUS.powi(2);
    let clipped = Vec3::ONE - (Vec3::splat(held) / light.max(Vec3::splat(1e-20))).min(Vec3::ONE);
    let scale = crate::psf::veil_scale(frame.look.glare.unwrap_or_default())
        * (180.0 / std::f32::consts::PI).powi(2);
    let veil = light * scale;
    let mut glare = SunGlare {
        sun: camera.extend(off).to_array(),
        veil: [veil.x, veil.y, veil.z, focal],
        clipped: clipped.extend(0.0).to_array(),
        ..SunGlare::default()
    };
    if let Some([x, y]) = place {
        // Where the tonemap looks for the clipped disc: the sun's centre and
        // its radius, in the frame's uv.
        let radius = crate::atmosphere::SUN_ANGULAR_RADIUS * focal / camera.z.powi(2);
        glare.disc = [x / w, y / h, radius / h, 1.0];
    }
    if let (Some([x, y]), Some(grid)) = (place, grid) {
        // What the grid's texels would sum to with the disc drawn on them:
        // its light over a texel's solid angle there, which shrinks as the
        // cube of the cosine away from the axis.
        let source =
            light * crate::atmosphere::SUN_DISC_DRAWN * grid.focal * grid.focal / camera.z.powi(3);
        // The disc's radius on the grid, as a circle of its area there.
        let radius = crate::atmosphere::SUN_ANGULAR_RADIUS * grid.focal / camera.z.powf(1.5);
        // Four taps of a linear filter as wide as that disc averaged into
        // texels and read through the glare texture's cubic filter: the
        // variances add (disc r²/4, texel 1/12, cubic 1/3, linear 1/6).
        let spread = (radius * radius / 4.0 + 0.25).sqrt();
        glare.at = [x, y, texel_px, spread];
        glare.source = [source.x, source.y, source.z, 1.0];
        glare.kernel = [
            grid.width as f32,
            grid.height as f32,
            grid.reach[0],
            grid.reach[1],
        ];
    }
    glare
}
