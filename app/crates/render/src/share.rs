//! # What this buys
//!
//! Handing a frame from the renderer to the compositor used to mean
//! `copy_texture_to_buffer`, an async map, and an upload into the compositor's
//! sprite atlas — the whole viewport across the memory bus twice, at frame
//! rate, with the second crossing on the UI thread. A shared target is memory
//! both can address, so the frame crosses nothing: the renderer's composite
//! pass writes it and the compositor's draw samples it.
//!
//! # What "shared" means
//!
//! The window's compositor is wgpu-based on every platform that has one, and
//! the renderer draws on the compositor's own device (see
//! [`crate::device::DeviceContext::adopt`]). So the shared target is an
//! ordinary texture. Same device, same queue: the compositor's draw is
//! ordered after the renderer's submit by the queue itself, and nothing here
//! has to fence anything.
//!
//! Where no window has offered its device (a headless run, a platform
//! the compositor does not draw), [`Shared::new`] answers `None`. The CPU
//! readback path is the only path there, and every `match` on a surface
//! still compiles.

use crate::gpu::{Channels, Gpu};

/// Set to refuse every shared surface, leaving the CPU readback path.
///
/// The fallback is the only path on a machine with no shareable memory, and
/// every such machine is one no test here runs on — so without a way to ask for
/// it, the code that keeps a bare host working would never be executed again.
/// This is that way. It is not a rendering mode: both paths draw the same
/// picture, which is exactly what a test that sets it should assert.
pub(crate) const WITHHOLD: &str = "LUMA_WITHHOLD_SHARED_SURFACES";

/// Retained: cloning keeps the memory alive past the target that drew it, so
/// a viewport torn down while its last frame is still on screen leaves a valid
/// picture rather than a freed one. `Send`, because the frame is drawn on the
/// renderer thread and painted on the UI thread — see [`platform`] for why
/// that is sound on each platform.
#[derive(Clone)]
pub struct Surface(platform::Handle);

impl Surface {
    /// The handle the compositor paints on this platform.
    #[must_use]
    pub fn source(&self) -> platform::Source {
        platform::source(&self.0)
    }

    /// Copy the texels out, unpadded, row-major: BGRA8 sRGB-encoded for an
    /// SDR frame, RGBA half-float linear for an HDR one.
    ///
    /// That copy is the cost this whole module exists to avoid, so this is
    /// for callers that genuinely need bytes — a test, an encoder — and never
    /// for putting a frame on screen.
    pub fn to_bytes(&self) -> Vec<u8> {
        platform::to_bytes(&self.0)
    }
}

impl std::fmt::Debug for Surface {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Surface").finish_non_exhaustive()
    }
}

/// Both views are created once and live as long as the target; neither the
/// renderer nor the compositor allocates per frame.
pub(crate) struct Shared {
    view: wgpu::TextureView,
    surface: Surface,
}

impl Shared {
    /// [`Channels::Bgra`] is the SDR target described below.
    /// [`Channels::Hdr`] is half-float linear light, which a compositor that
    /// presents HDR samples as it is.
    ///
    /// `None` is not an error: it is the honest answer on a device the
    /// compositor does not share (a headless run, a software fallback, a
    /// platform with no shared memory at all), and the caller's response is
    /// to keep reading frames back over the CPU, which still works. `Option`
    /// rather than `Result` is deliberate — there is no message here a user
    /// could act on, only a slower path.
    ///
    /// The renderer's view is sRGB, so the composite pass writes linear
    /// values and the hardware encodes them, exactly as it does into a staged
    /// target. The compositor's view is *not* sRGB, so it samples the encoded
    /// bytes unchanged — which is what its sprite atlas does with the same
    /// bytes. The asymmetry is the point: it is how the two paths produce one
    /// picture.
    pub(crate) fn new(gpu: &Gpu, width: u32, height: u32, channels: Channels) -> Option<Self> {
        Self::on(
            gpu.device(),
            gpu.queue(),
            gpu.is_adopted(),
            width,
            height,
            channels,
        )
    }

    pub(crate) fn on(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        adopted: bool,
        width: u32,
        height: u32,
        channels: Channels,
    ) -> Option<Self> {
        if std::env::var_os(WITHHOLD).is_some() {
            return None;
        }
        let (view, handle) =
            platform::allocate(device, queue, adopted, &descriptor(width, height, channels))?;
        Some(Self {
            view,
            surface: Surface(handle),
        })
    }

    pub(crate) fn view(&self) -> &wgpu::TextureView {
        &self.view
    }

    pub(crate) fn surface(&self) -> Surface {
        self.surface.clone()
    }
}

impl std::fmt::Debug for Shared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Shared").finish_non_exhaustive()
    }
}

/// No `COPY_SRC` by default: the point of this target is that nothing copies
/// out of it. A platform adds it only if its [`Surface::to_bytes`] needs it.
fn descriptor(width: u32, height: u32, channels: Channels) -> wgpu::TextureDescriptor<'static> {
    wgpu::TextureDescriptor {
        label: Some("shared-output"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: channels.format(),
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    }
}

#[cfg(any(
    target_os = "macos",
    target_os = "linux",
    target_os = "freebsd",
    target_os = "windows"
))]
mod platform {
    /// The texture, plus the device and queue that can read it back. All
    /// three are `Arc`-backed handles, and `wgpu` makes them `Send + Sync`.
    #[derive(Clone)]
    pub struct Handle {
        texture: wgpu::Texture,
        device: wgpu::Device,
        queue: wgpu::Queue,
    }

    pub type Source = wgpu::Texture;

    pub fn source(handle: &Handle) -> Source {
        handle.texture.clone()
    }

    /// Only an adopted device is one the compositor can see; a device this
    /// crate built for itself has a texture nobody else can bind.
    pub fn allocate(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        adopted: bool,
        descriptor: &wgpu::TextureDescriptor<'static>,
    ) -> Option<(wgpu::TextureView, Handle)> {
        if !adopted {
            return None;
        }
        // The compositor reads through a view with the sRGB suffix removed.
        // For the BGRA8 target that is the raw-byte view; a half-float target
        // has no suffix, and its one view is the one it is created with.
        let raw = descriptor.format.remove_srgb_suffix();
        let descriptor = wgpu::TextureDescriptor {
            // Sampled by the compositor, and readable for `to_bytes`.
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: if raw == descriptor.format {
                &[]
            } else {
                std::slice::from_ref(&BGRA8_RAW)
            },
            ..descriptor.clone()
        };
        let texture = device.create_texture(&descriptor);
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        Some((
            view,
            Handle {
                texture,
                device: device.clone(),
                queue: queue.clone(),
            },
        ))
    }

    const BGRA8_RAW: wgpu::TextureFormat = wgpu::TextureFormat::Bgra8Unorm;

    /// A synchronous copy-and-map: the staged path's readback, done once on
    /// demand instead of every frame.
    pub fn to_bytes(handle: &Handle) -> Vec<u8> {
        let size = handle.texture.size();
        let texel_bytes = handle
            .texture
            .format()
            .block_copy_size(None)
            .expect("a colour target has one block size");
        let row_bytes = size.width * texel_bytes;
        let bytes_per_row = row_bytes.div_ceil(256) * 256;
        let readback = handle.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("shared-readback"),
            size: u64::from(bytes_per_row) * u64::from(size.height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = handle
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("shared-readback"),
            });
        encoder.copy_texture_to_buffer(
            handle.texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(bytes_per_row),
                    rows_per_image: None,
                },
            },
            size,
        );
        handle.queue.submit([encoder.finish()]);
        let slice = readback.slice(..);
        slice.map_async(wgpu::MapMode::Read, |_| {});
        if handle
            .device
            .poll(wgpu::PollType::wait_indefinitely())
            .is_err()
        {
            return Vec::new();
        }
        let Ok(view) = slice.get_mapped_range() else {
            return Vec::new();
        };
        let mut pixels = Vec::with_capacity((row_bytes * size.height) as usize);
        for row in 0..size.height {
            let start = (row * bytes_per_row) as usize;
            pixels.extend_from_slice(&view[start..start + row_bytes as usize]);
        }
        pixels
    }
}

#[cfg(not(any(
    target_os = "macos",
    target_os = "linux",
    target_os = "freebsd",
    target_os = "windows"
)))]
mod platform {
    pub type Handle = std::convert::Infallible;
    pub type Source = std::convert::Infallible;

    pub fn source(handle: &Handle) -> Source {
        match *handle {}
    }

    pub fn allocate(
        _device: &wgpu::Device,
        _queue: &wgpu::Queue,
        _adopted: bool,
        _descriptor: &wgpu::TextureDescriptor<'static>,
    ) -> Option<(wgpu::TextureView, Handle)> {
        None
    }

    pub fn to_bytes(handle: &Handle) -> Vec<u8> {
        match *handle {}
    }
}

#[cfg(test)]
mod tests {
    use super::Shared;

    /// The whole mechanism in one assertion: a texture the renderer can draw
    /// into, whose pixels a second, independent reader sees.
    ///
    /// The device has to be adopted first, so the test plays the window: it
    /// makes a device and offers it through
    /// [`crate::device::DeviceContext::adopt`], then builds on it the way `Gpu::shared` would.
    #[test]
    fn a_rendered_shared_surface_is_readable_through_its_surface() {
        #[cfg(any(
            target_os = "macos",
            target_os = "linux",
            target_os = "freebsd",
            target_os = "windows"
        ))]
        {
            let instance = wgpu::Instance::default();
            let Ok(adapter) = pollster::block_on(
                instance.request_adapter(&wgpu::RequestAdapterOptions::default()),
            ) else {
                return;
            };
            let Ok((device, queue)) =
                pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                    // What the window's compositor asks for.
                    required_features: adapter.features() & wgpu::Features::SUBGROUP,
                    required_limits: wgpu::Limits {
                        max_storage_buffer_binding_size:
                            adapter.limits().max_storage_buffer_binding_size,
                        max_buffer_size: adapter.limits().max_buffer_size,
                        max_storage_buffers_per_shader_stage:
                            adapter.limits().max_storage_buffers_per_shader_stage,
                        max_sampled_textures_per_shader_stage:
                            adapter.limits().max_sampled_textures_per_shader_stage,
                        ..wgpu::Limits::default().using_resolution(adapter.limits())
                    },
                    ..Default::default()
                }))
            else {
                return;
            };
            crate::device::DeviceContext::adopt(
                std::sync::Arc::new(device),
                std::sync::Arc::new(queue),
                adapter,
                std::sync::Arc::new(|| false),
            );
        }
        let Ok(gpu) = crate::Gpu::build() else {
            return;
        };
        let Some(shared) = Shared::new(&gpu, 8, 4, super::Channels::Bgra) else {
            assert!(
                !cfg!(any(
                    target_os = "macos",
                    target_os = "linux",
                    target_os = "freebsd",
                    target_os = "windows"
                )),
                "an adopted wgpu device can always share"
            );
            return;
        };
        let mut encoder = gpu
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("shared-clear"),
            });
        encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("shared-clear"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: shared.view(),
                resolve_target: None,
                depth_slice: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color {
                        r: 0.0,
                        g: 0.0,
                        b: 1.0,
                        a: 1.0,
                    }),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        gpu.queue().submit([encoder.finish()]);
        gpu.device()
            .poll(wgpu::PollType::wait_indefinitely())
            .expect("device poll");

        let pixels = shared.surface().to_bytes();
        assert_eq!(
            &pixels[..4],
            &[255, 0, 0, 255],
            "blue in BGRA is B=255, R=0"
        );
    }
}
