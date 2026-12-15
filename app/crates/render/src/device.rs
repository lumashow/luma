use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};

pub struct DeviceContext {
    pub(crate) device: wgpu::Device,
    pub(crate) queue: wgpu::Queue,
    pub(crate) adapter: wgpu::Adapter,
    pub(crate) lost: Arc<AtomicBool>,
    pub(crate) adopted: bool,
}

static SHARED: Mutex<Option<Arc<DeviceContext>>> = Mutex::new(None);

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
    let slot = SHARED.try_lock().ok()?;
    slot.as_ref()
        .filter(|context| !context.is_lost())
        .map(|context| context.adapter_info())
}

impl DeviceContext {
    pub fn shared() -> anyhow::Result<Arc<Self>> {
        let mut slot = SHARED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(context) = slot.as_ref().filter(|context| !context.is_lost()) {
            return Ok(context.clone());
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
            lost,
            adopted: false,
        });
        *slot = Some(context.clone());
        Ok(context)
    }

    /// Adopt the window's live device before any renderer is constructed.
    pub fn adopt(
        device: Arc<wgpu::Device>,
        queue: Arc<wgpu::Queue>,
        adapter: wgpu::Adapter,
        lost: Arc<AtomicBool>,
    ) {
        let mut slot = SHARED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if slot.as_ref().is_some_and(|c| c.adopted && !c.is_lost()) {
            return;
        }
        *slot = Some(Arc::new(Self {
            device: (*device).clone(),
            queue: (*queue).clone(),
            adapter,
            lost,
            adopted: true,
        }));
    }

    pub fn adapter_info(&self) -> wgpu::AdapterInfo {
        self.adapter.get_info()
    }

    pub fn is_lost(&self) -> bool {
        self.lost.load(Ordering::Relaxed)
    }
}
