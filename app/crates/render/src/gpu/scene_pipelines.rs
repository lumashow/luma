use super::descriptors::depth_state;
use super::{Gpu, MSAA_SAMPLES, SCENE_FORMAT};

/// Below high quality it renders single
/// sampled, and the sample count is baked into a pipeline.
pub(super) struct ScenePipelines {
    pub(super) scene: wgpu::RenderPipeline,
    pub(super) truss: Option<wgpu::RenderPipeline>,
    pub(super) ground: wgpu::RenderPipeline,
    pub(super) surface_depth: wgpu::RenderPipeline,
    pub(super) grid: wgpu::RenderPipeline,
    pub(super) compass: wgpu::RenderPipeline,
    pub(super) cables: wgpu::RenderPipeline,
    pub(super) fading_wall: wgpu::RenderPipeline,
    /// Glass's three draws, in order (`fs_glass_tint` in `scene.wgsl`).
    pub(super) glass: [wgpu::RenderPipeline; 3],
    /// Every opaque draw's depth, no colour: drawn first in the scene pass
    /// so the lit draws shade only the surface each sample shows.
    pub(super) depth: wgpu::RenderPipeline,
}

/// Everything [`ScenePipelines`] is built from, kept so a second sample count
/// can be built when it is first asked for.
pub(super) struct ScenePipelineSource {
    pub(super) layout: wgpu::PipelineLayout,
    pub(super) scene: wgpu::ShaderModule,
    pub(super) grid: wgpu::ShaderModule,
    pub(super) cables: wgpu::ShaderModule,
}

const MESH_VERTEX_ATTRIBUTES: [wgpu::VertexAttribute; 4] = [
    wgpu::VertexAttribute {
        format: wgpu::VertexFormat::Float32x3,
        offset: 0,
        shader_location: 0,
    },
    wgpu::VertexAttribute {
        format: wgpu::VertexFormat::Float32x3,
        offset: 12,
        shader_location: 1,
    },
    wgpu::VertexAttribute {
        format: wgpu::VertexFormat::Float32x2,
        offset: 24,
        shader_location: 2,
    },
    wgpu::VertexAttribute {
        format: wgpu::VertexFormat::Float32x4,
        offset: 32,
        shader_location: 3,
    },
];

pub(super) fn mesh_vertex_layout() -> wgpu::VertexBufferLayout<'static> {
    wgpu::VertexBufferLayout {
        array_stride: 48,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &MESH_VERTEX_ATTRIBUTES,
    }
}

impl ScenePipelineSource {
    pub(super) fn build(&self, device: &wgpu::Device, samples: u32) -> ScenePipelines {
        let pipeline = |label: &str,
                        vs: &str,
                        fs: &str,
                        blend: Option<wgpu::BlendState>,
                        write_mask: wgpu::ColorWrites| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&self.layout),
                vertex: wgpu::VertexState {
                    module: &self.scene,
                    entry_point: Some(vs),
                    buffers: &[Some(mesh_vertex_layout())],
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &self.scene,
                    entry_point: Some(fs),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: SCENE_FORMAT,
                        blend,
                        write_mask,
                    })],
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                }),
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: Some(depth_state(blend.is_none())),
                multisample: wgpu::MultisampleState {
                    count: samples,
                    ..Default::default()
                },
                multiview_mask: None,
                cache: None,
            })
        };
        let lit = |label: &str, vs: &str, fs: &str, blend: Option<wgpu::BlendState>| {
            pipeline(label, vs, fs, blend, wgpu::ColorWrites::ALL)
        };
        let scene = lit("scene", "vs_main", "fs_main", None);
        let depth = pipeline(
            "scene-depth",
            "vs_main",
            "fs_depth",
            None,
            wgpu::ColorWrites::empty(),
        );
        let truss = (samples > 1).then(|| lit("truss", "vs_truss", "fs_truss", None));
        let ground = lit("ground", "vs_main", "fs_ground", None);
        // Lit as any surface is, then laid over the room by how much of it
        // shows; like the grid, it tests the room's depth and writes none.
        let fading_wall = lit(
            "fading-wall",
            "vs_main",
            "fs_main",
            Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
        );

        let blend = |color: [wgpu::BlendFactor; 2], alpha: [wgpu::BlendFactor; 2]| {
            let component =
                |[src_factor, dst_factor]: [wgpu::BlendFactor; 2]| wgpu::BlendComponent {
                    src_factor,
                    dst_factor,
                    operation: wgpu::BlendOperation::Add,
                };
            Some(wgpu::BlendState {
                color: component(color),
                alpha: component(alpha),
            })
        };
        use wgpu::BlendFactor::{One, OneMinusDstAlpha, OneMinusSrcAlpha, Src, Zero};
        let glass = [
            lit(
                "glass-tint",
                "vs_main",
                "fs_glass_tint",
                blend([Zero, Src], [One, OneMinusSrcAlpha]),
            ),
            lit(
                "glass-sky",
                "vs_main",
                "fs_glass_sky",
                blend([OneMinusDstAlpha, One], [Zero, One]),
            ),
            lit(
                "glass",
                "vs_main",
                "fs_glass",
                blend([One, One], [Zero, One]),
            ),
        ];

        let surface_depth = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("surface-depth"),
            layout: Some(&self.layout),
            vertex: wgpu::VertexState {
                module: &self.scene,
                entry_point: Some("vs_main"),
                buffers: &[Some(mesh_vertex_layout())],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &self.scene,
                entry_point: Some("fs_surface_depth"),
                targets: &[Some(wgpu::TextureFormat::R16Float.into())],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: Some(depth_state(true)),
            multisample: wgpu::MultisampleState {
                count: samples,
                ..Default::default()
            },
            multiview_mask: None,
            cache: None,
        });

        let grid = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("grid"),
            layout: Some(&self.layout),
            vertex: wgpu::VertexState {
                module: &self.grid,
                entry_point: Some("vs_main"),
                buffers: &[Some(mesh_vertex_layout())],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &self.grid,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: SCENE_FORMAT,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            primitive: wgpu::PrimitiveState::default(),
            // `depthWrite: false` — the grid tests against the stage but never
            // occludes it.
            depth_stencil: Some(depth_state(false)),
            multisample: wgpu::MultisampleState {
                count: samples,
                ..Default::default()
            },
            multiview_mask: None,
            cache: None,
        });

        // The grid's own state, with the grid's own module, down to a second
        // fragment entry point: the compass is the same quad, blended the same
        // way, and a divergent depth or blend choice here would be a second
        // answer to a settled question.
        let compass = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("compass"),
            layout: Some(&self.layout),
            vertex: wgpu::VertexState {
                module: &self.grid,
                entry_point: Some("vs_main"),
                buffers: &[Some(mesh_vertex_layout())],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &self.grid,
                entry_point: Some("fs_compass"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: SCENE_FORMAT,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: Some(depth_state(false)),
            multisample: wgpu::MultisampleState {
                count: samples,
                ..Default::default()
            },
            multiview_mask: None,
            cache: None,
        });

        // The grid's own state, with the grid's shader swapped out: both are
        // transparent scene-space affordances that test depth and never write
        // it, and a second blend or depth choice here would be a second answer
        // to the same question.
        let cables = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("cables"),
            layout: Some(&self.layout),
            vertex: wgpu::VertexState {
                module: &self.cables,
                entry_point: Some("vs_main"),
                buffers: &[Some(mesh_vertex_layout())],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &self.cables,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: SCENE_FORMAT,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: Some(depth_state(false)),
            multisample: wgpu::MultisampleState {
                count: samples,
                ..Default::default()
            },
            multiview_mask: None,
            cache: None,
        });

        ScenePipelines {
            scene,
            truss,
            ground,
            surface_depth,
            grid,
            compass,
            cables,
            fading_wall,
            glass,
            depth,
        }
    }
}

impl Gpu {
    /// What draws people, compiled when a venue first has some.
    pub(crate) fn crowd(&self) -> &crate::crowd::Pipelines {
        self.crowd.get_or_init(|| {
            crate::crowd::Pipelines::new(
                &self.device,
                &self.queue,
                [
                    &self.scene_layout,
                    self.environment.scene_layout(),
                    &self.cluster_layout,
                ],
                &self.fixture_shadow_layout,
                &super::wgsl::scene_wgsl(),
                SCENE_FORMAT,
                MSAA_SAMPLES,
            )
        })
    }

    pub(super) fn scene_pipelines(&self, samples: u32) -> &ScenePipelines {
        if samples == MSAA_SAMPLES {
            &self.scene_pipelines
        } else {
            self.scene_pipelines_single
                .get_or_init(|| self.scene_source.build(&self.device, samples))
        }
    }
}
