mod camera_export;
mod chrome;
mod crowd;
mod editing;
mod environment_panel;
mod fps_readout;
mod gpu;
mod navigation;
mod pick;
mod render_controls;
mod render_scale;
mod rig;
mod settings;
pub(crate) mod subject;
mod telemetry;
#[cfg(test)]
mod test_support;
mod tile;
pub(crate) mod tour;
mod usage;
mod view_panel;
mod viewport;

pub(crate) use chrome::{Chrome, visualizer};
pub(crate) use environment_panel::{
    ENVIRONMENT_PANEL_WIDTH, Section, dress_rows, environment_panel,
};
pub(crate) use navigation::{ZOOM_IN, ZOOM_OUT};
pub(crate) use rig::load_models;
pub use rig::scene;
pub(crate) use settings::Saves;
pub(crate) use subject::Lit;

use editing::*;
use fps_readout::*;
use gpu::*;
use navigation::*;
use pick::*;
use render_controls::*;
use render_scale::*;
use telemetry::*;
use view_panel::*;
use viewport::*;

use luma_lib::stage_render::VenueModels;
use luma_scene::asset::{Dimension, FileHash};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use glam::{Mat4, Quat, Vec2, Vec3};
use luma_core::library::Rig;
use luma_core::{Library, LibraryError, Luma};
use luma_lib::models::universe::UniverseState;
use luma_lib::stage_render;
use luma_render::{
    AsyncViewport, DrawnFrame, MetricSummary, Moment, SubmitOutcome, Wait, assets, build_frame_at,
    frame::EditorObject, house, scene_desc,
};
use luma_scene::{
    Aabb, Camera, ClickOrbit, ClickOrbitRelease, ClickOrbitUpdate, FlyKeys, Framing, GizmoHandle,
    GizmoMode, Insets, Marquee, MaterialHandle, MeshHandle, NodeContent, NodeFlags, PivotMode,
    SceneGraph, Selection, Surface, SurfaceHit, TransformTarget, TriMesh, View, Viewfinder,
    ZoomLimits, apply_rotation, apply_translation, bvh::MeshSource, coords, gizmo_scale, navigate,
};
use luma_scene::{environment::VenueEnvironment, strobe::FixtureClock};
use luma_ui::ladder;
use luma_ui::node::{AgentNode as _, Role};
use rune::{Cx, El, Tx, col, el, row, text};

use crate::geometry::Rect;
use crate::saved_cameras::Pose;
use crate::{Image as StageFrame, Popover};

pub(crate) const FOV_Y_DEG: f32 = 50.0;

const DEFAULT_ASPECT: f32 = 16.0 / 9.0;

/// The controls in the stage's top corners are boxes in the corners, so this is
/// a layout number and nothing else — see [`Visualizer::view_finder`] for why
/// it buys no camera distance.
const CORNER_INSET: f32 = 16.0;
const CORNER_CONTROL: f32 = 32.0;
const CORNER_GAP: f32 = 8.0;
/// Read by the overlay that draws the toolbar *and* by the camera fit, so the
/// two cannot drift: a rig framed to the whole pane is framed partly under
/// this chrome.
const TOOLBAR_OVERLAY_BOTTOM: f32 = 16.0;

/// Height of one control slab plus the hairline trim around it — the vertical
/// span the toolbar occupies, and so the band the fit keeps clear.
const OVERLAY_BAND: f32 = 30.0;

enum Status {
    Loading,
    Live,
    Empty(String),
}

pub struct Visualizer {
    /// The pane is derived from the active tab's subject venue every frame, and
    /// this is what that derivation is compared against — a stage already
    /// showing the right room is kept, GPU and all, rather than rebuilt because
    /// the eye moved between two tabs.
    pub(crate) venue_id: String,
    pub(crate) venue_name: String,
    /// Only the current rig's models. `None` while loading or for an empty group.
    models: VenueModels,
    /// A load can be superseded by another for the same keys after undo.
    model_batch: Arc<()>,
    /// The last batch of `models` the person was told had lost geometry.
    told_lost: Vec<FileHash>,
    /// Compared alongside [`Self::venue_id`] so moving between scores — of one
    /// track or of two — re-composites instead of tearing the stage down.
    subject: Option<Lit>,
    bass: Option<Bass>,
    /// The song the crowd dances to: the open score's.
    song: crowd::SongLoad,
    motors: luma_lib::motors::Motors,
    /// The score whose composite has actually *landed* on the render engine.
    ///
    /// Distinct from [`Self::subject`], which is what this stage has asked
    /// for: an install is a round trip, and between the ask and the answer the
    /// rig is still lit by the score before it. The toolbar reads this one, so
    /// what it names is what is on the light rather than what was intended.
    lit: Option<Lit>,
    /// Captured once, when the stage is built, so the answer cannot change under
    /// a running viewport.
    gpu_enabled: bool,
    status: Status,
    camera: Camera,
    framing: Framing,
    /// Set when a rig lands, cleared by the first prepaint that knows the
    /// viewport's shape. The opening pose is fitted to the *frame*, and
    /// nothing knows the frame's aspect until it has been laid out once — so
    /// framing is owed rather than done, and a rig that loads before the first
    /// layout still opens fitted instead of guessed.
    owes_opening_pose: bool,
    saved_pose: Option<Pose>,
    /// The opening pose has been taken. Until then the camera is a stand-in
    /// for a rig that has not landed, and saving it would overwrite the pose
    /// the venue is about to open on.
    posed: bool,
    /// The button held, and where the pointer last was: a pointer move carries
    /// a position, not a delta.
    drag: Option<(Drag, Vec2)>,
    /// The held right button's fly. Beside [`Self::drag`] rather than in it,
    /// because keys change it and a pointer anchor does not.
    fly: Option<Fly>,
    tour: Option<tour::Tour>,
    pointer_locked: bool,
    fly_speed: f32,
    pivot_dot: Option<(Vec3, Instant)>,
    editor_drag: Option<EditorDrag>,
    selection: Selection<EditorObject>,
    gizmo_mode: GizmoMode,
    /// The gizmo handle under the pointer, or the one being dragged — lit in
    /// the picture so the hand knows what it is about to grab. Recomputed on
    gizmo_hover: Option<GizmoHandle>,
    /// The element's size as the last frame laid it out. Three's orbit rates
    /// are all per element *height*, and a rate needs the height a frame
    /// earlier than prepaint can supply it.
    size: Vec2,
    viewport_origin: Vec2,
    /// A new device means the old was lost, and everything made on it goes.
    device: Option<rune::compose::DeviceKey>,
    venue_environment: VenueEnvironment,
    render_controls: RenderControls,
    pub(crate) settings: settings::Dock,
    settings_page: settings::Page,
    view_menu_open: bool,
    /// The part of the environment panel that is open.
    section: Option<Section>,
    presentation: bool,
    bottom_bar_visible: bool,
    /// An edit to the room or its haze was made here, so a rig read that
    /// lands later is older than what is on screen.
    pub(crate) environment_edited: bool,
    pub(crate) haze_edited: bool,
    fps_panel: Popover,
    /// The stage draws nothing while a show export renders, so the export has
    /// the GPU to itself.
    pub(crate) exporting: bool,
    /// The builder. `None` until the rig lands, and the one place a position
    /// is editable in this app — see [`crate::stage`].
    pub(crate) build: Option<crate::stage::Build>,
    pub(crate) rig_generation: u64,
    pub(crate) rigging: bool,
    /// Where the work light's dial is, as a fraction of its travel.
    pub(crate) work_light: f32,
    stage: Rc<RefCell<Stage>>,
}

enum Warming {
    Loading,
    Ready(assets::Library),
}

/// Everything that outlives a frame and must be reachable from a `'static`
/// paint closure.
#[derive(Default)]
struct Stage {
    scene: Option<scene_desc::Scene>,
    definitions: BTreeMap<String, luma_scene::definition::Definition>,
    lights: luma_lib::stage_render::StageLights,
    strobes: FixtureStrobes,
    lasers: luma_lib::laser::LaserRig,
    laser_test: Option<String>,
    gpu: Option<Gpu>,
    crowd: crowd::Crowd,
    /// The rig's meshes, floor and sky, read and decoded off the UI thread
    /// for the renderer's first frame, which waits for them. `None` once the
    /// renderer has them, or when it already had a library of its own.
    assets: Option<Warming>,
    /// What the previous frame painted, released only once the next one is on
    /// screen: an atlas entry dropped early leaves the view blank for a frame,
    /// and a shared surface released early is memory the compositor is still
    /// reading.
    previous: Option<StageFrame>,
    /// Hit-test world paired to `previous` by AsyncViewport serial.
    displayed_pick: Option<PickSnapshot>,
    /// Why the last frame did not draw. Written by the paint closure, which
    /// has no screen to put a message on, and read by the next `render`, which
    /// does — a viewport that failed silently is a black rectangle with no
    /// account of itself.
    error: Option<String>,
    /// The device pixels the last prepaint asked for, after both the pixel
    /// budget and the operator's percent. Written where that size is first
    /// known and read by the View panel's caption — a percent on its own cannot
    /// say what it actually bought.
    render_size: Option<(u32, u32)>,
    last_draw_ms: Option<f32>,
    last_cpu_ms: Option<f32>,
    last_gpu_ms: Option<f32>,
    /// The exposure the stage's camera had reached at the last frame that
    /// said, in stops: where it stays when its meter is switched off.
    exposure_ev: Option<f32>,
    /// Cold cluster rebuild time; zero on topology cache hits.
    last_cluster_ms: Option<f32>,
    /// Fixture shadow maps redrawn by the previous frame. Zero is the healthy
    /// steady state; a sustained non-zero run is tenancy churning.
    last_shadow_maps: Option<u32>,
    dynamic: DynamicBudget,
    lowering: Lowering,
    /// When the stage last asked for another frame, and when its prepaint last
    /// ran. Together these separate the two ways a frame can be late: the UI
    /// thread never ran one, or it ran one that took too long to reach the
    /// screen. Present-interval alone cannot tell those apart.
    requested_at: Option<Instant>,
    prepainted_at: Option<Instant>,
    renders_since_prepaint: u32,
    /// Rolling spacing of presented frames. Read against `last_gpu_ms` this is
    /// what separates a stage nobody is asking to repaint from one the GPU
    /// cannot keep up with; either alone is unattributable.
    last_present: Option<MetricSummary>,
    last_work: StageWork,
    hitches: HitchRing,
    /// A hitch report waiting for a caller that can reach the library. The
    /// paint closure notices the hitch but has no `Library`; `body` has one and
    /// runs every frame, so it drains this.
    pending_hitch: Option<Vec<FrameSample>>,
    told: usage::Told,
    /// The inputs of the last submitted frame, with what the renderer still
    /// needs to settle on them; `None` while inputs keep changing.
    idle: Option<(IdleKey, Settle)>,
    resting: bool,
    /// Recorded by a measuring element that is mounted whether or not there is
    /// a renderer, because the builder's own layer projects sockets into these
    /// bounds and must work with the device off — [`Self::displayed_pick`] and
    /// [`Visualizer::viewport_origin`] both exist only once a frame has been
    /// drawn.
    pane: Rect,
    exports: camera_export::Exports,
    readout: Readout,
    clock: StageClock,
}

pub(crate) type Bass = luma_lib::host_audio::TrackAudio;
