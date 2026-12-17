//! What the stage tells anonymous usage data (`luma_lib::usage`): the adapter
//! it draws on, and how fast it has been drawing once it has drawn for a
//! while. Each goes once a run.

use luma_lib::usage::{Device, Event, FrameRate, Gpu as Adapter};

use super::*;

/// Frames on screen before the rate is taken: past the launch, whose shader
/// builds and first uploads are not how the stage runs.
const RATE_AFTER: u32 = 1800;

#[derive(Default)]
pub(super) struct Told {
    adapter: bool,
    rate: bool,
    /// Frames that reached the screen, counted where one is delivered.
    pub(super) delivered: u32,
}

impl Visualizer {
    /// Costs two comparisons a frame once both have gone.
    pub(super) fn tell_usage(&self, library: &Library, size: (u32, u32)) {
        let mut stage = self.stage.borrow_mut();
        if !stage.told.adapter {
            // No device yet is no answer yet: the renderer makes it off this
            // thread, and this never waits for it.
            if let Some(info) = luma_render::device::adapter_in_use() {
                stage.told.adapter = true;
                log::info!("the stage draws on {} ({:?})", info.name, info.backend);
                library.usage(Event::stage_opened(Adapter {
                    name: Device::new(&info.name),
                    backend: match info.backend {
                        wgpu::Backend::Metal => "metal",
                        wgpu::Backend::Vulkan => "vulkan",
                        wgpu::Backend::Dx12 => "dx12",
                        wgpu::Backend::Gl => "gl",
                        _ => "other",
                    },
                    kind: match info.device_type {
                        wgpu::DeviceType::IntegratedGpu => "integrated",
                        wgpu::DeviceType::DiscreteGpu => "discrete",
                        wgpu::DeviceType::VirtualGpu => "virtual",
                        wgpu::DeviceType::Cpu => "cpu",
                        wgpu::DeviceType::Other => "other",
                    },
                }));
            }
        }
        if !stage.told.rate && stage.told.delivered >= RATE_AFTER {
            if let Some(present) = stage.last_present {
                stage.told.rate = true;
                library.usage(Event::frame_rate(FrameRate {
                    median_ms: present.p50_ms,
                    p95_ms: present.p95_ms,
                    quality: self.render_controls.quality.as_str(),
                    render_scale: u32::from(self.render_controls.render_scale_percent),
                    width: size.0,
                    height: size.1,
                }));
            }
        }
    }
}
