//! ```sh
//! cargo test -p luma-render --test gpu_recovery
//! ```
//!
//! The window's GPU can be lost at any time, by a driver reset or a fault in
//! another program. The window then makes another and lends it, and the stage
//! must draw again on that one, with no renderer built in between on a device
//! the window cannot sample.
//!
//! One test to a binary, deliberately: the device is the process's.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use luma_render::assets::Library;
use luma_render::device::{is_the_windows, DeviceContext};
use luma_render::scene_desc::{CameraPose, Environment, RenderSettings, Scene};
use luma_render::{build_frame_with, warm, warming, AsyncViewport, Frame, Presented, Warming};

const PATIENCE: Duration = Duration::from_secs(120);

fn frame() -> Frame {
    let mut render = RenderSettings::dark_stage(48.0, 0.5);
    render.environment = Environment::DARK;
    render.sun = None;
    let scene = Scene {
        id: "gpu-recovery".into(),
        times: vec![0.0],
        camera: CameraPose {
            position: [4.5, 3.0, 5.0],
            target: [0.0, 0.8, 0.0],
        },
        editing: false,
        aim_arrows: false,
        render,
        selected_fixture_ids: Vec::new(),
        editor: Default::default(),
        fixtures: Vec::new(),
        pieces: Vec::new(),
        state: BTreeMap::new(),
    };
    let mut library = Library::new(luma_scene::meshes_root());
    build_frame_with(&scene, &BTreeMap::new(), &|_, _| None, 0.0, &mut library).unwrap()
}

/// A window's device, which can be lost.
struct WindowGpu {
    device: wgpu::Device,
    lost: Arc<AtomicBool>,
}

impl WindowGpu {
    /// Makes one, and lends it to the renderer as the window's compositor
    /// does. `None` on a machine with no usable GPU.
    fn lend() -> Option<Self> {
        let instance = wgpu::Instance::default();
        let adapter =
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
                .ok()?;
        if !adapter.features().contains(wgpu::Features::SUBGROUP) {
            return None;
        }
        let limits = adapter.limits();
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            required_features: adapter.features()
                & (wgpu::Features::TIMESTAMP_QUERY | wgpu::Features::SUBGROUP),
            required_limits: wgpu::Limits {
                max_storage_buffer_binding_size: limits.max_storage_buffer_binding_size,
                max_buffer_size: limits.max_buffer_size,
                max_storage_buffers_per_shader_stage: limits.max_storage_buffers_per_shader_stage,
                max_sampled_textures_per_shader_stage: limits.max_sampled_textures_per_shader_stage,
                ..wgpu::Limits::default().using_resolution(limits)
            },
            ..Default::default()
        }))
        .ok()?;
        let lost = Arc::new(AtomicBool::new(false));
        device.set_device_lost_callback({
            let lost = lost.clone();
            move |_, _| lost.store(true, Ordering::Release)
        });
        DeviceContext::adopt(
            Arc::new(device.clone()),
            Arc::new(queue),
            adapter,
            Arc::new({
                let lost = lost.clone();
                move || lost.load(Ordering::Acquire)
            }),
        );
        warm();
        Some(Self { device, lost })
    }

    fn lose(self) {
        self.device.destroy();
        let deadline = Instant::now() + PATIENCE;
        while !self.lost.load(Ordering::Acquire) {
            assert!(Instant::now() < deadline, "nobody was told of the loss");
            let _ = self.device.poll(wgpu::PollType::Poll);
            std::thread::yield_now();
        }
    }
}

fn wait_until_ready() {
    let deadline = Instant::now() + PATIENCE;
    loop {
        match warming() {
            Warming::Ready { .. } => return,
            Warming::Unavailable(error) => panic!("the renderer gave up: {error}"),
            Warming::Cold | Warming::Compiling => {}
        }
        assert!(Instant::now() < deadline, "the renderer was never built");
        std::thread::yield_now();
    }
}

/// Draw a frame on a viewport of its own, and whether the window can sample it.
fn draws_for_the_window() -> bool {
    let mut viewport = AsyncViewport::new();
    viewport.set_subframes(1);
    viewport.submit(frame(), 160, 120);
    let deadline = Instant::now() + PATIENCE;
    loop {
        if let Some(drawn) = viewport.take_next() {
            let drawn = drawn.expect("the frame rendered");
            return matches!(drawn.image, Presented::Shared(_));
        }
        assert!(Instant::now() < deadline, "no frame was ever drawn");
        std::thread::yield_now();
    }
}

#[test]
fn the_stage_draws_again_on_the_windows_next_gpu() {
    let Some(first) = WindowGpu::lend() else {
        return;
    };

    // Lost while its shaders compile, and replaced before that build ends.
    first.lose();
    let second = WindowGpu::lend().expect("the GPU was there a moment ago");
    wait_until_ready();
    assert!(draws_for_the_window());

    // Lost while it draws. Until the window has another there is nothing to
    // draw on, whoever asks and however often.
    second.lose();
    assert!(!is_the_windows());
    warm();
    assert!(DeviceContext::shared().is_err());
    assert!(!matches!(warming(), Warming::Ready { .. }));

    WindowGpu::lend().expect("the GPU was there a moment ago");
    wait_until_ready();
    assert!(is_the_windows());
    assert!(draws_for_the_window());
}
