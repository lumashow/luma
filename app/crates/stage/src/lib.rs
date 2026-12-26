#![recursion_limit = "256"]

pub mod baking;
mod compositor;
pub mod display;
mod fullscreen;
mod geometry;
mod saved_cameras;
pub mod stage;
mod visualizer;
pub mod waveform;

use luma_core::session::Stored;
use luma_core::{Action, Area, Event, Luma};
use rune::{Cx, El, Tx};

pub use compositor::{Compositor, FEATURES, Host, Image, Pixels, SLOT, Shown, Slot, warm_renderer};
pub use stage::elements;
pub use visualizer::{Visualizer, scene};

pub fn install<S: Host>(app: rune::App<S>) -> rune::App<S> {
    app.gpu_limits(limits)
        // Rune's native Metal backend implements only the part of wgpu Rune
        // draws with; luma-render needs wgpu's own Metal backend.
        .gpu_backend(rune::GpuBackend::Wgpu)
        .wide_color(display::headroom().is_some())
        .compositor(Compositor::new())
}

/// What luma-render asks of a device it makes itself
/// (app/crates/render/src/device.rs): the haze cache's storage, the scene
/// pass's seventeen textures.
fn limits(adapter: &wgpu::Limits, limits: &mut wgpu::Limits) {
    limits.max_storage_buffer_binding_size = adapter.max_storage_buffer_binding_size;
    limits.max_buffer_size = adapter.max_buffer_size;
    limits.max_storage_buffers_per_shader_stage = adapter.max_storage_buffers_per_shader_stage;
    limits.max_sampled_textures_per_shader_stage = adapter.max_sampled_textures_per_shader_stage;
    limits.max_texture_dimension_2d = adapter.max_texture_dimension_2d;
}

pub fn offscreen_gpu() -> Result<rune::render::Gpu, String> {
    rune::render::set_gpu_limits(limits);
    rune::render::Gpu::try_with_features(rune::render::Gpu::instance(), None, FEATURES)
}

pub struct StageArea {
    pub(crate) visualizer: Option<Visualizer>,
    pub(crate) saved_cameras: saved_cameras::SavedCameras,
    pub(crate) camera_tour: Stored<bool>,
    /// Whether `camera_tour` holds the signed-in account's answer yet: a
    /// score restored at launch opens before the read lands.
    pub(crate) camera_tour_read: bool,
    pub(crate) fullscreen: Option<fullscreen::State>,
    pub(crate) window_full_screen: std::cell::Cell<bool>,
    pub(crate) refocus: bool,
    pub(crate) builder: stage::Page,
    pub(crate) saves: visualizer::Saves,
    /// What the "Compiling shaders…" plate was last drawn for: it is the
    /// view's, and nothing else wakes it when the renderer's pipelines finish.
    warming: luma_render::Warming,
    baking: baking::Watch,
}

/// The renderer's worker must not be touching the device while the process
/// exits: a headless run that did not wait for its frame in flight crashed on
/// that thread about one time in three. The area lives as long as the app.
impl Drop for StageArea {
    fn drop(&mut self) {
        if let Some(state) = self.visualizer.as_mut() {
            state.shut_down();
        }
    }
}

pub const AREA: Area = Area::new("stage")
    .install(|s| {
        if let Ok(cache) = luma_lib::storage::cache_dir() {
            luma_render::keep_bakes_in(cache.join("bakes"));
        }
        s.insert_area(StageArea {
            visualizer: None,
            saved_cameras: saved_cameras::empty(),
            camera_tour: Stored::new(visualizer::tour::KEY).per_account(),
            camera_tour_read: false,
            fullscreen: None,
            window_full_screen: Default::default(),
            refocus: false,
            warming: luma_render::Warming::Cold,
            baking: baking::Watch::default(),
            builder: stage::Page::default(),
            saves: Default::default(),
        });
        saved_cameras::load(s);
        s.stage.preview = Some(preview);
        s.stage.waveform = Some(waveform::link());
    })
    .on_action(on_action)
    .on_event(on_event)
    .on_frame(on_frame);

pub(crate) fn area(s: &Luma) -> &StageArea {
    s.area::<StageArea>()
}

pub(crate) fn area_mut(s: &mut Luma) -> &mut StageArea {
    s.area_mut::<StageArea>()
}

pub(crate) fn visualizer_mut(s: &mut Luma) -> Option<&mut Visualizer> {
    area_mut(s).visualizer.as_mut()
}

pub fn stage_pane(s: &Luma, cx: &mut Cx<Luma>) -> Option<El> {
    let state = area(s).visualizer.as_ref()?;
    if fullscreen::presented(s) {
        return Some(fullscreen::placeholder());
    }
    let venue_tools = stage::controls(s, cx);
    Some(visualizer::visualizer(
        s,
        state,
        visualizer::Chrome::Embedded { venue_tools },
        cx,
    ))
}

pub fn environment_panel(s: &Luma, _cx: &mut Cx<Luma>) -> Option<El> {
    let state = area(s).visualizer.as_ref()?;
    Some(visualizer::environment_panel(s, state))
}

pub const ENVIRONMENT_PANEL_WIDTH: f32 = visualizer::ENVIRONMENT_PANEL_WIDTH;

pub fn fullscreen(s: &Luma, cx: &mut Cx<Luma>) -> Option<El> {
    fullscreen::content(s, cx)
}

pub fn fullscreen_presented(s: &Luma) -> bool {
    fullscreen::presented(s)
}

/// The shell stops drawing its regions under the fullscreen stage once it
/// has grown over the whole window.
pub fn fullscreen_covers(s: &Luma) -> bool {
    fullscreen::covers(s)
}

fn on_action(s: &mut Luma, action: Action, tx: &mut Tx) -> bool {
    let zoom = |s: &mut Luma, factor| {
        visualizer_mut(s)
            .map(|state| state.zoom(factor, None))
            .is_some()
    };
    // A fly takes W and E, so the gizmo's letters are off while it is held.
    let gizmo = |s: &mut Luma, mode| {
        visualizer_mut(s)
            .filter(|state| !state.flying())
            .map(|state| state.set_gizmo_mode(mode))
            .is_some()
    };
    match action {
        Action::ToggleVisualizerFullscreen => fullscreen::toggle(s, tx),
        Action::DismissVisualizerFullscreen => fullscreen::dismiss(s, tx),
        Action::ZoomStageIn => zoom(s, visualizer::ZOOM_IN),
        Action::ZoomStageOut => zoom(s, visualizer::ZOOM_OUT),
        Action::ExportStageCamera => visualizer_mut(s).map(Visualizer::export_camera).is_some(),
        Action::FocusStageSelection => visualizer_mut(s).map(Visualizer::frame_view).is_some(),
        Action::GizmoTranslate => gizmo(s, luma_scene::GizmoMode::Translate),
        Action::GizmoRotate => gizmo(s, luma_scene::GizmoMode::Rotate),
        Action::DismissOverlay if s.shell.overlay.is_none() => visualizer_mut(s)
            .filter(|state| state.settings.is_open())
            .map(|state| state.settings.close())
            .is_some(),
        // CancelBuild runs the whole Escape ladder before the
        // builder's rung, so a field or card on the Rig page closes first.
        Action::CancelBuild if s.act(Action::DismissOverlay, tx) => true,
        action => stage::on_action(s, action, tx),
    }
}

fn on_event(s: &mut Luma, event: &Event, tx: &mut Tx) {
    match event {
        Event::SignedIn => visualizer::tour::load(s),
        // The stage open now takes it at once; one opened later reads it
        // with the rest of its settings.
        Event::SettingsRead(values) => {
            if let Some(state) = visualizer_mut(s) {
                state.show_frame_rate(values.stage_frame_rate);
            }
        }
        Event::LasersShown { venue, rig } => {
            if let Some(state) = visualizer_mut(s).filter(|state| &state.venue_id == venue) {
                state.set_lasers(rig.clone());
            }
        }
        Event::LaserTest(projector) => {
            if let Some(state) = visualizer_mut(s) {
                state.set_laser_test(projector.clone());
            }
        }
        _ => {}
    }
    stage::on_event(s, event, tx);
}

fn on_frame(s: &mut Luma, _clock: f64, tx: &mut Tx) -> bool {
    let mut changed = visualizer::subject::sync_visualizer(s);
    saved_cameras::save_camera(s);
    changed |= visualizer::tour::sync_camera_tour(s);
    changed |= fullscreen::sync(s, tx);
    changed |= sync_warming(s, tx);
    changed |= baking::sync(s, tx);
    let presentation = fullscreen::presented(s);
    let camera = visualizer_mut(s).map(|state| {
        changed |= state.frame(presentation, tx);
        changed |= state.readout_changed();
        state.camera()
    });
    // The view carries the camera as a reading, so a moved camera is a
    // changed view.
    changed |= s.stage.camera != camera;
    s.stage.camera = camera;
    changed
}

fn sync_warming(s: &mut Luma, tx: &mut Tx) -> bool {
    use luma_render::Warming;
    let now = luma_render::warming();
    let waits = matches!(now, Warming::Cold | Warming::Compiling);
    if waits
        && area(s)
            .visualizer
            .as_ref()
            .is_some_and(Visualizer::gpu_enabled)
    {
        tx.wake_after(std::time::Duration::from_millis(50));
    }
    if area(s).warming == now {
        return false;
    }
    let before = std::mem::replace(&mut area_mut(s).warming, now);
    // Ready is left only by losing the GPU, also for one ready again already.
    if matches!(before, Warming::Ready { .. }) {
        log::warn!("the GPU was lost: the stage starts again on the next one");
        if let Some(state) = visualizer_mut(s) {
            state.gpu_lost();
        }
        s.emit(Event::GpuLost, tx);
        // The window lends its next device, which warms it. A renderer with a
        // device of its own is nobody else's to start.
        luma_render::warm();
    }
    true
}

/// A picker's still uses the open stage's render settings when one is up.
fn preview(s: &Luma) -> luma_core::preview::Build {
    let settings = area(s).visualizer.as_ref().map(Visualizer::render_settings);
    Box::new(move |rig, size| {
        let definitions: std::collections::BTreeMap<_, _> = rig
            .definitions
            .iter()
            .map(|(path, def)| (path.clone(), luma_scene::definition::Definition::from(def)))
            .collect();
        let mut scene = visualizer::scene(rig, &definitions, rig.environment, rig.haze);
        if let Some(settings) = settings {
            scene.render = settings;
        }
        luma_lib::stage_render::Sequence::install(
            scene,
            definitions,
            rig.lasers.clone(),
            luma_lib::stage_render::StageLights::new(&rig.fixtures, &rig.definitions),
            luma_lib::resources::meshes_root(None),
            luma_lib::stage_render::Aim::View(luma_scene::View::Front),
            None,
            size,
            None,
        )
    })
}

impl Host for Luma {
    fn stage(&mut self, slot: Slot) -> Shown {
        // Out of the area for the call, which also reads the library.
        let Some(mut state) = area_mut(self).visualizer.take() else {
            return Shown {
                image: None,
                animating: false,
            };
        };
        let shown = state.prepaint(&self.library, slot);
        if state.starts_after_window() {
            // The next turn of the loop, when this frame is on the queue.
            self.handle().update_if(|s, _| {
                if let Some(state) = visualizer_mut(s) {
                    state.window_drew();
                }
                false
            });
        }
        area_mut(self).visualizer = Some(state);
        shown
    }
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(crate) struct Popover {
    open: bool,
}

impl Popover {
    pub(crate) fn is_open(self) -> bool {
        self.open
    }

    pub(crate) fn close(&mut self) {
        self.open = false;
    }

    pub(crate) fn toggle(&mut self) {
        self.open = !self.open;
    }
}
