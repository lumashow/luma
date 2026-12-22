use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex, MutexGuard, PoisonError,
};

pub struct DeviceContext {
    pub(crate) device: wgpu::Device,
    pub(crate) queue: wgpu::Queue,
    pub(crate) adapter: wgpu::Adapter,
    pub(crate) lost: Lost,
    pub(crate) adopted: bool,
}

/// Whether a device is gone. Asked, not told: a renderer that goes on with a
/// lost device panics in wgpu, so the answer cannot wait for a frame.
pub type Lost = Arc<dyn Fn() -> bool + Send + Sync>;

/// The one device of the process.
enum Shared {
    /// Whoever needs one makes it.
    Unmade,
    Live(Arc<DeviceContext>),
    /// The window's was lost, and the window makes the next. One made here
    /// meanwhile would be a device the window cannot sample.
    AwaitsWindow,
}

static SHARED: Mutex<Shared> = Mutex::new(Shared::Unmade);

impl Shared {
    /// A lost device is let go as soon as anyone asks: on D3D12 there is no
    /// new one while anything holds the old.
    fn now() -> MutexGuard<'static, Self> {
        let mut shared = SHARED.lock().unwrap_or_else(PoisonError::into_inner);
        if let Self::Live(context) = &*shared {
            if context.is_lost() {
                *shared = if context.adopted {
                    Self::AwaitsWindow
                } else {
                    Self::Unmade
                };
            }
        }
        shared
    }
}

/// The haze kernels exchange ballots and quad values through subgroup
/// operations (`haze_cache.wgsl`); a device without them cannot render.
pub(crate) fn require_subgroups(
    features: wgpu::Features,
    adapter: &wgpu::AdapterInfo,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        features.contains(wgpu::Features::SUBGROUP),
        "{} ({:?}, driver {} {}) has no subgroup operations, which Luma's renderer requires",
        adapter.name,
        adapter.backend,
        adapter.driver,
        adapter.driver_info,
    );
    Ok(())
}

/// The adapter of the device in use, if there is one. Never makes a device
/// and never waits for one being made, so a frame can ask.
pub fn adapter_in_use() -> Option<wgpu::AdapterInfo> {
    match &*SHARED.try_lock().ok()? {
        Shared::Live(context) if !context.is_lost() => Some(context.adapter_info()),
        _ => None,
    }
}

/// Whether the device in use is the window's, so that what is made on it can
/// be drawn there.
#[must_use]
pub fn is_the_windows() -> bool {
    matches!(&*Shared::now(), Shared::Live(context) if context.adopted)
}

pub(crate) fn awaits_window() -> bool {
    matches!(*Shared::now(), Shared::AwaitsWindow)
}

impl DeviceContext {
    /// Fails while the window owes its next device: see [`Self::adopt`].
    pub fn shared() -> anyhow::Result<Arc<Self>> {
        let mut shared = Shared::now();
        match &*shared {
            Shared::Live(context) => return Ok(Arc::clone(context)),
            Shared::AwaitsWindow => {
                anyhow::bail!("the GPU was lost, and the window has no new one yet")
            }
            Shared::Unmade => {}
        }
        // `WGPU_BACKEND=vulkan` keeps a software Vulkan driver such as
        // lavapipe (eight-lane subgroups) from losing to a GL adapter.
        let instance =
            wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            apply_limit_buckets: false,
            ..Default::default()
        }))?;
        require_subgroups(adapter.features(), &adapter.get_info())?;
        let features =
            wgpu::Features::SUBGROUP | (adapter.features() & wgpu::Features::TIMESTAMP_QUERY);
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                label: Some("luma"),
                required_features: features,
                required_limits: wgpu::Limits {
                    // The lit-interval cache pool is one storage binding of
                    // roughly 4 B × blocks × shadow slots plus its payload
                    // table; the 128 MiB default caps it below 4K.
                    max_storage_buffer_binding_size:
                        adapter.limits().max_storage_buffer_binding_size,
                    max_buffer_size: adapter.limits().max_buffer_size,
                    // The cache adds three storage buffers to the native haze
                    // kernel's eight.
                    max_storage_buffers_per_shader_stage:
                        adapter.limits().max_storage_buffers_per_shader_stage,
                    // The scene pass reads seventeen textures once the cloud
                    // shadow map is among them; the default allows sixteen.
                    max_sampled_textures_per_shader_stage:
                        adapter.limits().max_sampled_textures_per_shader_stage,
                    ..wgpu::Limits::default().using_resolution(adapter.limits())
                },
                ..Default::default()
            }))?;
        let lost = Arc::new(AtomicBool::new(false));
        device.set_device_lost_callback({
            let lost = lost.clone();
            move |reason, message| {
                lost.store(true, Ordering::Relaxed);
                log::error!("luma device lost ({reason:?}): {message}");
            }
        });
        let context = Arc::new(Self {
            device,
            queue,
            adapter,
            lost: Arc::new(move || lost.load(Ordering::Relaxed)),
            adopted: false,
        });
        *shared = Shared::Live(Arc::clone(&context));
        Ok(context)
    }

    /// Adopt the window's live device before any renderer is constructed, and
    /// each one the window makes after it lost the last.
    pub fn adopt(
        device: Arc<wgpu::Device>,
        queue: Arc<wgpu::Queue>,
        adapter: wgpu::Adapter,
        lost: Lost,
    ) {
        let mut shared = Shared::now();
        if matches!(&*shared, Shared::Live(context) if context.adopted) {
            return;
        }
        *shared = Shared::Live(Arc::new(Self {
            device: (*device).clone(),
            queue: (*queue).clone(),
            adapter,
            lost,
            adopted: true,
        }));
    }

    /// The window has a device the renderer cannot use, so none is coming
    /// from there.
    pub fn go_without_the_window() {
        let mut shared = Shared::now();
        if matches!(*shared, Shared::AwaitsWindow) {
            *shared = Shared::Unmade;
        }
    }

    pub fn adapter_info(&self) -> wgpu::AdapterInfo {
        self.adapter.get_info()
    }

    pub fn is_lost(&self) -> bool {
        (self.lost)()
    }
}
