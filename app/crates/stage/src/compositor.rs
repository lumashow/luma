use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use luma_render::DisplayRange;
use rune::compose::{DeviceKey, Frame};

pub const SLOT: u32 = 0x5747;

/// The stage's key among the copy path's upload targets; waveform strips use
/// their ids, which start at one.
const STAGE_UPLOAD: u32 = 0;

#[derive(Clone, Copy, Debug)]
pub struct Slot {
    /// Device pixels.
    pub size: (u32, u32),
    /// Points, from the window's top left.
    pub origin: [f32; 2],
    /// Device pixels per point.
    pub scale: f32,
    pub display: DisplayRange,
    /// Changes when the window moves to another GPU, after which nothing made
    /// on the earlier one may be drawn.
    pub device: DeviceKey,
    /// A window in the background is throttled, so its frames say little about
    /// the GPU.
    pub window_active: bool,
    /// A screenshot: the picture must be the frame this call submits, which
    /// a window would only show a frame or two later.
    pub still: bool,
}

#[derive(Clone)]
pub enum Image {
    Shared(luma_render::Surface),
    Pixels(Arc<Pixels>),
}

/// BGRA8 sRGB-encoded texels for SDR, RGBA half-float linear for HDR, row
/// major, no row padding.
pub struct Pixels {
    pub width: u32,
    pub height: u32,
    pub hdr: bool,
    pub bytes: Vec<u8>,
}

pub struct Shown {
    pub image: Option<Image>,
    pub animating: bool,
}

pub trait Host: 'static {
    /// Called only on frames whose tree holds the slot.
    fn stage(&mut self, slot: Slot) -> Shown;
}

pub struct Compositor {
    device: Option<Device>,
    animating: bool,
    /// The completeness bar's fog, while a frame shows it; it starts over
    /// empty each time the bar appears.
    fog: Option<crate::fog::Sim>,
}

struct Device {
    key: DeviceKey,
    /// Set when this device was lent to `luma_render`: the flag it reads to
    /// know the device is gone, after which it builds its renderer again on
    /// the next device lent.
    lent: Option<Arc<AtomicBool>>,
    paint: Paint,
    fog: crate::fog::Paint,
}

impl Default for Compositor {
    fn default() -> Self {
        Self::new()
    }
}

/// Start the stage's renderer on a device of its own, for an app with no
/// window to lend it one: its frames then reach the compositor as pixels.
pub fn warm_renderer() {
    luma_render::warm();
}

impl Compositor {
    pub fn new() -> Self {
        Self {
            device: None,
            animating: false,
            fog: None,
        }
    }

    /// `lend`: hand the device to `luma_render`, so its frames are shared
    /// textures on it rather than pixels copied up.
    fn adopt<S>(&mut self, f: &Frame<'_, S>, lend: Option<&wgpu::Adapter>) {
        if self
            .device
            .as_ref()
            .is_some_and(|device| device.key == f.device_key())
        {
            return;
        }
        self.release();
        let lent = lend
            .filter(|adapter| {
                // `luma-render` requires subgroup operations; on Windows DX12
                // without `dxcompiler.dll` beside the executable, Rune falls
                // back to FXC (SM 5.1) which lacks `SUBGROUP`. Lending that
                // device traps `luma-render` in "The GPU is unavailable"
                // instead of letting it open a subgroup-capable device of its
                // own (e.g. Vulkan or DX12 with DXC).
                adapter.features().contains(wgpu::Features::SUBGROUP)
                    && f.device.features().contains(wgpu::Features::SUBGROUP)
            })
            .map(|adapter| {
                let lost = Arc::new(AtomicBool::new(false));
                luma_render::device::DeviceContext::adopt(
                    Arc::new(f.device.clone()),
                    Arc::new(f.queue.clone()),
                    adapter.clone(),
                    lost.clone(),
                );
                crate::waveform::ADOPTED.store(true, Ordering::Release);
                lost
            });
        if lend.is_some() {
            luma_render::warm();
        }
        self.device = Some(Device {
            key: f.device_key(),
            lent,
            paint: Paint::new(f.device),
            fog: crate::fog::Paint::new(f.device),
        });
    }

    fn release(&mut self) {
        if let Some(lost) = self.device.take().and_then(|device| device.lent) {
            lost.store(true, Ordering::Release);
            crate::waveform::ADOPTED.store(false, Ordering::Release);
        }
    }
}

/// The renderer composites into a half-float target only when the window's
/// surface is one, and the surface is one only when the app asked for wide
/// colour because [`crate::display::headroom`] found an HDR display.
fn display_range(format: wgpu::TextureFormat) -> DisplayRange {
    match crate::display::headroom() {
        Some(headroom) if format == wgpu::TextureFormat::Rgba16Float => {
            DisplayRange::Hdr { headroom }
        }
        _ => DisplayRange::Sdr,
    }
}

impl<S: Host> rune::compose::Compositor<S> for Compositor {
    fn features(&self) -> wgpu::Features {
        FEATURES
    }

    fn render(&mut self, f: &mut Frame<'_, S>) {
        let adapter = f.adapter().cloned();
        self.compose(f, adapter.as_ref(), false);
    }

    fn release_gpu(&mut self) {
        self.release();
    }

    fn animating(&self) -> bool {
        self.animating
    }
}

pub const FEATURES: wgpu::Features = wgpu::Features::SUBGROUP
    .union(wgpu::Features::IMMEDIATES)
    .union(wgpu::Features::TIMESTAMP_QUERY);

impl Compositor {
    /// `gpu` should be made with [`FEATURES`]. The stage's renderer is not lent
    /// `gpu`: it draws on its own device ([`warm_renderer`]) and its frames are
    /// copied in, so a fault on one app's device is that app's alone.
    pub fn render_offscreen<S: 'static>(
        &mut self,
        gpu: &rune::render::Gpu,
        ui: &mut rune::render::Renderer,
        target: &rune::render::Offscreen,
        rt: &mut rune::Runtime<S>,
        still: bool,
    ) {
        match (rt as &mut dyn std::any::Any).downcast_mut::<rune::Runtime<luma_core::Luma>>() {
            Some(rt) => self.render_offscreen_with(gpu, ui, target, rt, still),
            None => {
                ui.render_runtime_to_offscreen(&gpu.device, &gpu.queue, target, rt);
            }
        }
    }

    fn render_offscreen_with<S: Host>(
        &mut self,
        gpu: &rune::render::Gpu,
        ui: &mut rune::render::Renderer,
        target: &rune::render::Offscreen,
        rt: &mut rune::Runtime<S>,
        still: bool,
    ) {
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        ui.upload_images(&gpu.device, &gpu.queue, &mut rt.images);
        let mut f = Frame {
            device: &gpu.device,
            queue: &gpu.queue,
            encoder: &mut encoder,
            target: &target.view,
            format: target.format(),
            size: (target.width, target.height),
            dt: 0.,
            update_ms: 0.,
            rt,
            ui,
        };
        self.compose(&mut f, None, still);
        if still {
            target.copy(&mut encoder);
        }
        gpu.queue.submit([encoder.finish()]);
    }

    fn compose<S: Host>(
        &mut self,
        f: &mut Frame<'_, S>,
        lend: Option<&wgpu::Adapter>,
        still: bool,
    ) {
        self.adopt(f, lend);
        self.animating = false;
        let Some(device) = self.device.as_mut() else {
            return f.draw_ui();
        };
        // What each effect slot shows this frame: its painter index, the
        // texture, and where it goes in window device pixels.
        let mut shows: Vec<(u32, Source, [f32; 4])> = Vec::new();
        if let Some((index, rect, scale)) = f
            .effect_slot(SLOT)
            .map(|slot| (slot.index, slot.rect, slot.scale))
        {
            let shown = f.rt.state.stage(Slot {
                size: (
                    rect[2].round().max(1.0) as u32,
                    rect[3].round().max(1.0) as u32,
                ),
                origin: [rect[0] / scale, rect[1] / scale],
                scale,
                display: display_range(f.format),
                device: device.key,
                window_active: f.rt.window_focused(),
                still,
            });
            self.animating = shown.animating;
            if let Some(source) = shown
                .image
                .and_then(|image| device.paint.source(f.device, f.queue, STAGE_UPLOAD, image))
            {
                shows.push((index, source, rect));
            }
        }
        let strips: Vec<(u32, u32, [f32; 4], f32)> = f
            .effect_slots()
            .filter(|slot| slot.mark == crate::waveform::MARK)
            .map(|slot| (slot.index, slot.data[0].to_bits(), slot.rect, slot.scale))
            .collect();
        for (index, id, rect, scale) in strips {
            let Some((image, place)) = crate::waveform::draw(id, rect, scale) else {
                continue;
            };
            if let Some(source) = device.paint.source(f.device, f.queue, id, image) {
                shows.push((index, source, place));
            }
        }
        let fog = f
            .effect_slots()
            .find(|slot| slot.mark == luma_core::stage_links::fog::MARK)
            .map(|slot| (slot.index, slot.data));
        let fog = match fog {
            Some((index, data)) => {
                let sim = self.fog.get_or_insert_with(crate::fog::Sim::new);
                if luma_ui::runtime::Runtime::with(|runtime| runtime.reduced_motion) {
                    sim.still();
                } else {
                    sim.advance(f.dt as f32);
                    self.animating = true;
                }
                device.fog.upload(f.queue, sim);
                Some(crate::fog::Shown::new(index, data, sim))
            }
            None => {
                self.fog = None;
                None
            }
        };
        if shows.is_empty() && fog.is_none() {
            return f.draw_ui();
        }
        let (gpu, queue, clear) = (f.device, f.queue, f.rt.clear_color());
        if fog.is_some() {
            device.fog.pipeline(gpu, f.format);
            device.fog.pipeline(gpu, wgpu::TextureFormat::Rgba16Float);
        }
        let fog_paint = &device.fog;
        let paint = &mut device.paint;
        paint.keep(shows.len());
        for (_, source, _) in &shows {
            paint.group(gpu, source);
        }
        paint.pipeline(gpu, f.format);
        paint.pipeline(gpu, wgpu::TextureFormat::Rgba16Float);
        let paint = &*paint;
        f.ui.set_fade_stops(f.rt.fade_stops());
        f.ui.prepare(gpu, queue, &mut f.rt.text.atlas, &f.rt.instances, f.size);
        f.ui.draw_with(f.encoder, f.target, clear, &mut |pass, site| {
            if let Some((_, source, place)) = shows.iter().find(|(index, ..)| *index == site.index)
            {
                paint.draw(pass, site, source, *place);
            }
            if let Some(shown) = fog.as_ref().filter(|shown| shown.index == site.index) {
                fog_paint.draw(pass, site, shown);
            }
        });
    }
}

/// Rune's scissor for the slot cut to the slot itself: a picture placed past
/// the slot's edge (a strip led in from the left) shows only inside it.
fn slot_scissor(site: &rune::render::EffectSite<'_>) -> [u32; 4] {
    let [x, y, w, h] = site.instance.rect;
    let (left, top) = (x - site.origin[0], y - site.origin[1]);
    let [sx, sy, sw, sh] = site.scissor;
    let x0 = (left.max(0.) as u32).max(sx);
    let y0 = (top.max(0.) as u32).max(sy);
    let x1 = ((left + w).max(0.).ceil() as u32).min(sx + sw);
    let y1 = ((top + h).max(0.).ceil() as u32).min(sy + sh);
    [x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0)]
}

#[derive(Clone)]
struct Source {
    texture: wgpu::Texture,
    linear: bool,
}

#[cfg(any(
    target_os = "macos",
    target_os = "linux",
    target_os = "freebsd",
    target_os = "windows"
))]
fn shared_texture(surface: &luma_render::Surface) -> wgpu::Texture {
    surface.source()
}

#[cfg(not(any(
    target_os = "macos",
    target_os = "linux",
    target_os = "freebsd",
    target_os = "windows"
)))]
fn shared_texture(surface: &luma_render::Surface) -> wgpu::Texture {
    match surface.source() {}
}

const PAINT: &str = r#"
struct Place { rect: vec4<f32>, viewport: vec2<f32>, dst_encoded: f32, src_linear: f32, opacity: f32 }
var<immediate> place: Place;
@group(0) @binding(0) var image: texture_2d<f32>;
@group(0) @binding(1) var filtering: sampler;
struct Out { @builtin(position) position: vec4<f32>, @location(0) uv: vec2<f32> }
@vertex
fn vs(@builtin(vertex_index) i: u32) -> Out {
    let corner = vec2<f32>(f32(i & 1u), f32(i >> 1u));
    let at = (place.rect.xy + corner * place.rect.zw) / place.viewport * 2.0 - 1.0;
    return Out(vec4<f32>(at.x, -at.y, 0.0, 1.0), corner);
}
fn decode(c: vec3<f32>) -> vec3<f32> {
    return select(pow((c + 0.055) / 1.055, vec3<f32>(2.4)), c / 12.92, c <= vec3<f32>(0.04045));
}
fn encode(c: vec3<f32>) -> vec3<f32> {
    let k = max(c, vec3<f32>(0.0));
    return select(1.055 * pow(k, vec3<f32>(1.0 / 2.4)) - 0.055, k * 12.92, k <= vec3<f32>(0.0031308));
}
@fragment
fn fs(in: Out) -> @location(0) vec4<f32> {
    let c = textureSample(image, filtering, in.uv).rgb;
    let linear = select(decode(c), c, place.src_linear > 0.5);
    let out = select(linear, encode(linear), place.dst_encoded > 0.5);
    return vec4<f32>(out * place.opacity, place.opacity);
}
"#;

struct Paint {
    module: wgpu::ShaderModule,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    pipelines: Vec<(wgpu::TextureFormat, wgpu::RenderPipeline)>,
    /// One per target the renderer rotates through; the oldest goes first.
    groups: Vec<(wgpu::Texture, wgpu::BindGroup)>,
    /// The copy path's upload targets, by what they show (the stage, or a
    /// waveform strip's id), and the frame last written to each.
    uploads: Vec<(u32, Source, Arc<Pixels>)>,
    /// Bind groups kept past what this frame shows.
    spare: usize,
}

impl Paint {
    fn new(device: &wgpu::Device) -> Paint {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("stage-paint"),
            source: wgpu::ShaderSource::Wgsl(PAINT.into()),
        });
        let entry = |binding, ty| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty,
            count: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("stage-paint"),
            entries: &[
                entry(
                    0,
                    wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                ),
                entry(
                    1,
                    wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                ),
            ],
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        Paint {
            module,
            layout,
            sampler,
            pipelines: Vec::new(),
            groups: Vec::new(),
            uploads: Vec::new(),
            spare: 8,
        }
    }

    fn source(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        key: u32,
        image: Image,
    ) -> Option<Source> {
        match image {
            Image::Shared(surface) => {
                let texture = shared_texture(&surface);
                let linear = texture.format() == wgpu::TextureFormat::Rgba16Float;
                Some(Source { texture, linear })
            }
            Image::Pixels(pixels) => {
                let upload = self.uploads.iter().position(|(shows, ..)| *shows == key);
                if let Some((_, source, written)) = upload.map(|at| &self.uploads[at])
                    && Arc::ptr_eq(written, &pixels)
                {
                    return Some(source.clone());
                }
                let format = if pixels.hdr {
                    wgpu::TextureFormat::Rgba16Float
                } else {
                    wgpu::TextureFormat::Bgra8Unorm
                };
                let texel = if pixels.hdr { 8 } else { 4 };
                if pixels.bytes.len() != (pixels.width * pixels.height * texel) as usize {
                    return None;
                }
                let size = wgpu::Extent3d {
                    width: pixels.width,
                    height: pixels.height,
                    depth_or_array_layers: 1,
                };
                let reuse = upload.map(|at| self.uploads.remove(at).1).filter(|source| {
                    source.texture.format() == format && source.texture.size() == size
                });
                let source = reuse.unwrap_or_else(|| Source {
                    texture: device.create_texture(&wgpu::TextureDescriptor {
                        label: Some("stage-upload"),
                        size,
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format,
                        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                        view_formats: &[],
                    }),
                    linear: pixels.hdr,
                });
                queue.write_texture(
                    source.texture.as_image_copy(),
                    &pixels.bytes,
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(pixels.width * texel),
                        rows_per_image: Some(pixels.height),
                    },
                    size,
                );
                self.uploads.push((key, source.clone(), pixels));
                Some(source)
            }
        }
    }

    fn pipeline(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) {
        if self.pipelines.iter().any(|(f, _)| *f == format) {
            return;
        }
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("stage-paint"),
            bind_group_layouts: &[Some(&self.layout)],
            immediate_size: 48,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("stage-paint"),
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

    fn group(&mut self, device: &wgpu::Device, source: &Source) {
        if self.groups.iter().any(|(t, _)| *t == source.texture) {
            return;
        }
        // The renderer keeps a handful of targets in flight; eight bind groups
        // past what the frame shows outlast the rotation without holding dead
        // targets for ever.
        if self.groups.len() >= self.spare {
            self.groups.remove(0);
        }
        // The shared BGRA8 target is sRGB for the renderer, which writes linear
        // values through it; sampled through its plain view it reads back the
        // encoded bytes, as the copy path's upload does.
        let view = source.texture.create_view(&wgpu::TextureViewDescriptor {
            format: Some(source.texture.format().remove_srgb_suffix()),
            ..Default::default()
        });
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("stage-paint"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        });
        self.groups.push((source.texture.clone(), group));
    }

    fn keep(&mut self, shown: usize) {
        self.spare = 8 + shown;
    }

    /// `place` is in window device pixels.
    fn draw(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        site: &rune::render::EffectSite<'_>,
        source: &Source,
        place: [f32; 4],
    ) {
        let Some((_, pipeline)) = self.pipelines.iter().find(|(f, _)| *f == site.format) else {
            return;
        };
        let Some((_, group)) = self.groups.iter().find(|(t, _)| *t == source.texture) else {
            return;
        };
        let [x, y, w, h] = place;
        let scissor = slot_scissor(site);
        let place = [
            x - site.origin[0],
            y - site.origin[1],
            w,
            h,
            site.size[0] as f32,
            site.size[1] as f32,
            if site.srgb_blend { 1.0 } else { 0.0 },
            if source.linear { 1.0 } else { 0.0 },
            site.opacity,
            0.0,
            0.0,
            0.0,
        ];
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, group, &[]);
        pass.set_immediates(0, bytemuck::cast_slice(&place));
        let [sx, sy, sw, sh] = scissor;
        if sw == 0 || sh == 0 {
            return;
        }
        pass.set_scissor_rect(sx, sy, sw, sh);
        pass.draw(0..4, 0..1);
        let [sx, sy, sw, sh] = site.scissor;
        pass.set_scissor_rect(sx, sy, sw, sh);
    }
}
