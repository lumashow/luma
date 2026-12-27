//! Tinted glass in the light's way. Solid pieces block a light by its shadow
//! map; each light with glass in front of it has a second map beside that
//! one, of the colour the glass leaves and how near the light it stands
//! (`shaders/glass_map.wgsl`). A stage without glass allocates and draws none.
use crate::frame::{Draw, FixtureCone, Frame, Transparent};
use crate::gpu::CASCADE_COUNT;
use crate::shadow::ShadowCacheKey;

const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
/// Half the cascades' own resolution: a pane's colours are coarser than its
/// frame, whose edge the shadow map draws.
const SUN_SIZE: u32 = 1024;
const FIXTURE_SIZE: u32 = 256;
/// The most fixtures at once that shine through glass. One past them is not
/// tinted.
const MOST_FIXTURES: usize = 64;

/// The group-0 binding of the sun's maps in the scene and the shafts, and
/// the binding of the fixtures' beside the fixtures' shadow maps.
pub(crate) const BINDING: u32 = 31;

pub(crate) fn layout_entry(visibility: wgpu::ShaderStages) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding: BINDING,
        visibility,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: true },
            view_dimension: wgpu::TextureViewDimension::D2Array,
            multisampled: false,
        },
        count: None,
    }
}

/// `frame`'s glass draws, as a range of its draws.
pub(crate) fn draws(frame: &Frame) -> std::ops::Range<usize> {
    let opaque = frame.draws.len() - frame.transparent.len();
    let glass = frame
        .transparent
        .iter()
        .take_while(|kind| **kind == Transparent::Glass)
        .count();
    opaque..opaque + glass
}

/// The same, in an order the camera does not change ([`Frame::steady`]).
pub(crate) fn steady(frame: &Frame) -> Vec<&Draw> {
    frame.steady(frame.draws[draws(frame)].iter())
}

pub(crate) fn pipeline(
    device: &wgpu::Device,
    module: &wgpu::ShaderModule,
    lights: &wgpu::BindGroupLayout,
    material: &wgpu::BindGroupLayout,
    vertices: wgpu::VertexBufferLayout<'static>,
) -> wgpu::RenderPipeline {
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("glass-light"),
        bind_group_layouts: &[Some(lights), Some(material)],
        immediate_size: 0,
    });
    // Panes behind one another multiply; the depth kept is the pane nearest
    // the light.
    let blend = wgpu::BlendState {
        color: wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::Zero,
            dst_factor: wgpu::BlendFactor::Src,
            operation: wgpu::BlendOperation::Add,
        },
        alpha: wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::One,
            dst_factor: wgpu::BlendFactor::One,
            operation: wgpu::BlendOperation::Max,
        },
    };
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("glass-light"),
        layout: Some(&layout),
        vertex: wgpu::VertexState {
            module,
            entry_point: Some("vs_glass_light"),
            buffers: &[Some(vertices)],
            compilation_options: Default::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module,
            entry_point: Some("fs_glass_light"),
            targets: &[Some(wgpu::ColorTargetState {
                format: FORMAT,
                blend: Some(blend),
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: Default::default(),
        }),
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    })
}

/// One light's maps, a layer each, with what each layer was last drawn for.
struct Maps {
    view: wgpu::TextureView,
    layers: Vec<(wgpu::TextureView, Option<ShadowCacheKey>)>,
}

impl Maps {
    fn new(device: &wgpu::Device, label: &str, size: u32, layers: usize) -> Self {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d {
                width: size,
                height: size,
                depth_or_array_layers: layers.max(1) as u32,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        Self {
            view: texture.create_view(&wgpu::TextureViewDescriptor {
                dimension: Some(wgpu::TextureViewDimension::D2Array),
                ..Default::default()
            }),
            layers: (0..layers as u32)
                .map(|layer| {
                    let view = texture.create_view(&wgpu::TextureViewDescriptor {
                        dimension: Some(wgpu::TextureViewDimension::D2),
                        base_array_layer: layer,
                        array_layer_count: Some(1),
                        ..Default::default()
                    });
                    (view, None)
                })
                .collect(),
        }
    }

    /// Room for `layers`, or none at all.
    fn ensure(&mut self, device: &wgpu::Device, label: &str, size: u32, layers: usize) {
        let held = self.layers.len();
        if (layers == 0) != (held == 0) || layers > held {
            let size = if layers == 0 { 1 } else { size };
            *self = Self::new(device, label, size, layers);
        }
    }

    /// The layer to draw, if what it holds is not `key`'s.
    fn stale(&mut self, layer: usize, key: ShadowCacheKey) -> Option<wgpu::TextureView> {
        let (view, held) = &mut self.layers[layer];
        (held.replace(key) != Some(key)).then(|| view.clone())
    }
}

pub(crate) struct Glass {
    /// A single empty layer: nothing is behind glass.
    none: wgpu::TextureView,
    sun: Maps,
    fixtures: Maps,
}

impl Glass {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        let empty = || Maps::new(device, "glass-none", 1, 0);
        Self {
            none: empty().view,
            sun: empty(),
            fixtures: empty(),
        }
    }

    /// Room for what this frame's lights shine through: the sun's cascades
    /// if `sunlit`, and `fixtures` cones.
    pub(crate) fn ensure(&mut self, device: &wgpu::Device, sunlit: bool, fixtures: usize) {
        let cascades = if sunlit { CASCADE_COUNT } else { 0 };
        self.sun.ensure(device, "glass-sun", SUN_SIZE, cascades);
        let fixtures = match fixtures {
            0 => 0,
            some => some.next_power_of_two().max(8),
        };
        self.fixtures
            .ensure(device, "glass-fixtures", FIXTURE_SIZE, fixtures);
    }

    pub(crate) fn sun(&self) -> &wgpu::TextureView {
        &self.sun.view
    }

    pub(crate) fn fixtures(&self) -> &wgpu::TextureView {
        &self.fixtures.view
    }

    pub(crate) fn none(&self) -> &wgpu::TextureView {
        &self.none
    }

    pub(crate) fn stale_cascade(
        &mut self,
        cascade: usize,
        key: ShadowCacheKey,
    ) -> Option<wgpu::TextureView> {
        self.sun.stale(cascade, key)
    }

    pub(crate) fn stale_fixture(
        &mut self,
        layer: usize,
        key: ShadowCacheKey,
    ) -> Option<wgpu::TextureView> {
        self.fixtures.stale(layer, key)
    }
}

/// Which of `cones` shine on any of the glass, `panes` its bounding spheres:
/// the layer each takes, in order.
pub(crate) fn layers<'a>(
    cones: impl Iterator<Item = Option<&'a FixtureCone>>,
    panes: &[(glam::Vec3, f32)],
) -> Vec<Option<usize>> {
    let mut next = 0;
    cones
        .map(|cone| {
            let cone = cone.filter(|_| !panes.is_empty() && next < MOST_FIXTURES)?;
            let direction = cone.direction.try_normalize()?;
            panes
                .iter()
                .any(|&(centre, radius)| {
                    crate::light_index::cone_reaches_sphere(
                        cone.apex(),
                        direction,
                        cone.apex_reach(),
                        cone.cos_field,
                        centre,
                        radius,
                    )
                })
                .then(|| {
                    next += 1;
                    next - 1
                })
        })
        .collect()
}

pub(crate) fn pass<'a>(
    encoder: &'a mut wgpu::CommandEncoder,
    layer: &wgpu::TextureView,
    timestamps: Option<wgpu::RenderPassTimestampWrites>,
) -> wgpu::RenderPass<'a> {
    encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("glass-light"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: layer,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(wgpu::Color {
                    a: 0.0,
                    ..wgpu::Color::WHITE
                }),
                store: wgpu::StoreOp::Store,
            },
        })],
        depth_stencil_attachment: None,
        timestamp_writes: timestamps,
        ..Default::default()
    })
}

/// The bounding spheres of `frame`'s glass, world space.
pub(crate) fn spheres(
    frame: &Frame,
    sphere: impl Fn(&Draw) -> (glam::Vec3, f32),
) -> Vec<(glam::Vec3, f32)> {
    frame.draws[draws(frame)].iter().map(sphere).collect()
}
