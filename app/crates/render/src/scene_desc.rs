//! The catalogue is frozen data, and this module is its deserialiser. Edit the
//! JSON directly when a scene must change.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use luma_scene::asset::{AssetRef, Dimension, FileHash, ModelRef, Placement, MODEL_SIZE_M};
use luma_scene::definition::Definition;
use luma_scene::environment::{HazeAppearance, SkyParams, VenueEnvironment, VenueHaze};
use luma_scene::mesh::Glb;
use luma_scene::truss::Procedural;
use serde::{de::Error as _, Deserialize, Deserializer, Serialize};

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Catalogue {
    /// Jitter subframes the original capture settled through before shooting.
    /// The renderer averages a fixed number of subframes instead, so
    /// the output is deterministic.
    pub warmup_frames: u32,
    pub viewport: Viewport,
    pub device_scale_factor: f32,
    pub definitions: BTreeMap<String, Definition>,
    pub scenes: Vec<Scene>,
}

/// CSS pixels; multiply by `device_scale_factor` for the captured buffer.
#[derive(Debug, Deserialize, Serialize)]
pub struct Viewport {
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Scene {
    /// Stable id; also the filename stem of every frame.
    pub id: String,
    /// Clock values, in seconds, this scene is captured at.
    pub times: Vec<f32>,
    pub camera: CameraPose,
    pub editing: bool,
    /// Sits beside `editing` rather than inside [`Editor`] because it is a
    /// property of the *picture asked for*, not of what a running editor is
    /// doing: an agent's venue render carries it and has no editor at all.
    #[serde(default)]
    pub aim_arrows: bool,
    pub render: RenderSettings,
    /// Drives the selection outline, and its first entry is the primary.
    pub selected_fixture_ids: Vec<String>,
    /// Live editor state: what the app's selection and gizmo are doing right
    /// now. Never captured — the catalogue describes a picture, and this is
    /// what a *running* editor draws over one. `selected_fixture_ids` predates
    /// it and stays where the goldens write it, so the selection is spelled in
    /// two fields and `overlay::pivot` is the one reader of both.
    #[serde(skip)]
    pub editor: Editor,
    pub fixtures: Vec<Fixture>,
    pub pieces: Vec<Piece>,
    /// Fixed primitive state per `"<fixtureId>:<head>"` key.
    pub state: BTreeMap<String, PrimitiveState>,
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Editor {
    /// Selected stage pieces. Fixtures are in [`Scene::selected_fixture_ids`].
    pub selected_piece_ids: Vec<String>,
    /// The subset of [`Self::selected_piece_ids`] the transform gizmo may
    /// stand on. Selection and grab-ability are two facts: a snapped piece is
    /// selected and highlighted like anything else, but its pose is a relation
    /// and the widget must not offer axes over one — so the highlight reads
    /// the full list and [`crate::overlay::pivot`] reads only this one.
    pub gizmo_piece_ids: Vec<String>,
    pub gizmo: luma_scene::GizmoMode,
    /// UVZ frame and joint freedoms used by every handle.
    pub gizmo_space: luma_scene::gizmo::GizmoSpace,
    /// The handle under the pointer (or being dragged), lit so the hand knows
    /// what it is about to grab before it grabs it.
    pub hover: Option<luma_scene::GizmoHandle>,
    /// What the builder is about to do, drawn over the room it would change.
    /// Empty on every screen that is not the stage page.
    pub build: Build,
}

/// Poses are in data space, the convention [`Piece::pos`]/[`Piece::rot`] use, so
/// the drawer converts them with `three_pose_from_data` exactly as it does a
/// placed piece. Everything here is derived state — the resolver's answer for
/// the current pointer — and is rebuilt each frame rather than edited.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Build {
    /// A list rather than one, because a row is previewed the same way a single
    /// piece is — the operator adjusting a count is asking "what would eight
    /// look like", and one ghost could only answer it one light at a time.
    pub ghosts: Vec<Ghost>,
    pub measure: Option<Measure>,
    pub sockets: Vec<SocketMark>,
    /// The piece the current landing would attach to, lit so the hand knows
    /// what it is placing *onto* before it commits — the constraint-first
    /// answer to "where is this going".
    pub host: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Ghost {
    /// The held piece's shape, drawn flat rather than lit.
    pub geometry: Geometry,
    /// When the held thing is a light: its definition key, so the overlay can
    /// draw the *housing* the commit will draw ([`crate::frame`]'s
    /// `housing_draws`) instead of standing `geometry` in for it. `geometry`
    /// stays the fallback for a definition the catalogue has not loaded.
    pub fixture: Option<String>,
    /// Data-space position.
    pub pos: [f32; 3],
    /// Data-space Euler triple.
    pub rot: [f32; 3],
    /// Uniform scale of `geometry`, as [`Piece::scale`]. A light's housing
    /// ignores it and is drawn at the definition's own size.
    pub scale: f32,
    /// A ghost the resolver would refuse — drawn red rather than white. Only
    /// the extend run raises it: its refusal is a length past a measured gap,
    /// and the red ghost is the measurement answering. A refused *placement*
    /// pushes no ghost at all — the preview vanishing is that refusal.
    pub refused: bool,
}

/// Both ends are data-space points; the metres readout that belongs beside them
/// is a UI element the app projects, never geometry from this layer.
#[derive(Debug, Clone, PartialEq)]
pub struct Measure {
    pub from: [f32; 3],
    pub to: [f32; 3],
    /// The run does not fit — the same refusal the ghost shows.
    pub refused: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SocketMark {
    /// Data-space position of the joint.
    pub pos: [f32; 3],
    /// Outward normal in data space, so the mark can lean the way the joint
    /// faces.
    pub normal: [f32; 3],
    pub state: SocketMarkState,
}

/// How prominent a socket mark is, from "there is a joint here" to "release and
/// it lands on this one".
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum SocketMarkState {
    /// A joint that exists; nothing is aiming at it.
    #[default]
    Open,
    /// The held piece could mate here.
    Compatible,
    /// The held piece is snapped to it right now.
    Latched,
}

/// Y-up camera space, the space the catalogue stores camera poses in.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct CameraPose {
    pub position: [f32; 3],
    pub target: [f32; 3],
}

/// The render settings the renderer reads. There is no bloom, and
/// the device pixel ratio belongs to the capture, not to the renderer.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RenderSettings {
    /// Background and image-based ambient approximation. It is independent of
    /// both the sun and fixture haze, so a black venue can still have either.
    pub environment: Environment,
    pub haze: HazeSettings,
    /// `None` means genuinely off.
    pub sun: Option<DirectionalLight>,
    /// The floor's ruler, drawn over the finished picture as the gizmos are:
    /// it looks the same in the dark and in the sun.
    pub show_grid: bool,
    /// Whether the venue's ground plane is drawn. Off for renders whose
    /// subject is a single piece (the palette thumbnails), on everywhere a
    /// room is the subject.
    pub show_floor: bool,
    /// Whether flown pieces are drawn hanging on rigging cables. Room chrome,
    /// like the two above: off for a render whose subject is one piece, on
    /// wherever the subject is a rig.
    pub show_cables: bool,
    /// Whether unlit editor gizmos are drawn — today the downstage compass
    /// arrow on the floor (`shaders/grid.wgsl`), which is the one piece of
    /// chrome the renderer paints without being asked for it.
    ///
    /// One flag for the class, not one per glyph: a gizmo is display UI that
    /// stands *in* the scene, and every one of them is wrong for the same
    /// reason at the same moment — a beauty render, a thumbnail, a plate for
    /// print. A second gizmo joins this flag. Aim arrows are not gizmos in
    /// this sense: `Scene::aim_arrows` is an explicit request for a diagram,
    /// and keeps its own switch.
    pub show_gizmos: bool,
    /// `environment` and `sun` above are this value's bounds-free half, already
    /// resolved by [`crate::house::fill`]; this field is what the frame builder
    /// needs to hang the house rig, which it cannot do until it knows how big
    /// the room is. `None` means the subject is not a room — a palette
    /// thumbnail, or a tracked contract capture — and no house is hung.
    pub house: Option<VenueEnvironment>,
    /// The room's size, `[width, depth, height]` in metres, when it has one:
    /// four walls and a ceiling are drawn around a floor centred on the
    /// origin, and the house rig hangs under that ceiling. `None` is open
    /// floor.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub room: Option<[f32; 3]>,
    /// How light that room's walls and ceiling are painted, as
    /// [`luma_scene::venue::wall_shade`].
    #[serde(skip_serializing_if = "is_default_wall_shade")]
    pub wall_shade: f32,
    /// `None` — the default everywhere, including every tracked contract
    /// capture — means no atmosphere: the background is
    /// [`Environment::background`] and the probe, if any, is an authored HDR.
    /// `Some` replaces all three of the background, the ambient probe and the
    /// directional light with one self-consistent atmosphere; see
    /// [`SkyParams`].
    pub sky: Option<SkyParams>,
    /// Renderer diagnostic output. `Pbr` is the authored display path.
    pub debug_view: DebugView,
    /// The camera: exposure, tone curve and glare. Every constructor starts at
    /// [`Look::NEUTRAL`], the picture the tracked images were captured with;
    /// the live stage, and an agent's stills of it, set the stage's own.
    pub look: Look,
    pub fixture_surface_lighting: bool,
    pub fixture_shadows: bool,
    /// Retained shadow maps for all fixtures instead of the 16-map budget.
    pub geometry_shadows: bool,
    pub cluster_debug: bool,
    /// The bounced light: a view choice for this session, never saved.
    /// Starts as [`BounceView::ON`].
    #[serde(skip)]
    pub bounce: BounceView,
    /// Vertical field of view, degrees.
    pub fov: f32,
    /// How much work the renderer may spend per frame. A device choice, not
    /// the room's look; see [`Quality`]. Omitted when high, so descriptors
    /// written before it existed serialize unchanged.
    #[serde(skip_serializing_if = "Quality::is_high")]
    pub quality: Quality,
    /// Positional shadow anchor of the golden catalogue's directional light.
    /// Not serialized; only the golden catalogue adapter sets it, so the
    /// orthographic shadow projection of those captures stays byte-exact.
    #[serde(skip)]
    pub(crate) golden_shadow_eye: Option<[f32; 3]>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BounceView {
    /// Light surfaces by what the lit stage sends on to them, not the
    /// house's flat fill and the sky probe alone.
    pub enabled: bool,
}

impl BounceView {
    /// On: where every view starts.
    pub const ON: Self = Self { enabled: true };
}

impl Default for BounceView {
    fn default() -> Self {
        Self::ON
    }
}

/// `High` is the reference picture. `Medium` is for a laptop GPU: it lowers
/// multisampling, the far-field fog grid's resolution and the haze shadow
/// walk's detail, and it coarsens haze shadows further while the camera
/// moves. `Low` keeps Medium's budgets and marches no haze at all: each
/// beam is a closed-form line integral through uniform haze, with no haze
/// shadows, gobos or density variation, and there are no sun shafts and no
/// haze glow. Low also redraws fewer moved fixture shadow maps a frame,
/// takes the bounced light more coarsely, and estimates ambient visibility
/// at half resolution. Callers lower the haze
/// and output resolutions themselves, because those are already their own
/// settings.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Quality {
    #[default]
    High,
    Medium,
    /// No volumetric marching: analytic beams.
    Low,
}

impl Quality {
    pub const ALL: [Self; 3] = [Self::High, Self::Medium, Self::Low];

    /// Whether this is [`Self::High`]; serde's skip test.
    #[must_use]
    pub fn is_high(&self) -> bool {
        *self == Self::High
    }

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::High => "high",
            Self::Medium => "medium",
            Self::Low => "low",
        }
    }

    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|level| level.as_str() == name)
    }

    /// The viewer's haze `steps` (stochastic samples per gobo beam) and
    /// `resolution` (the haze target's fraction of the output), limited to
    /// what this level affords.
    #[must_use]
    pub fn limit_haze(self, steps: u32, resolution: f32) -> (u32, f32) {
        let budget = crate::quality::QualityBudget::of(self);
        (
            budget.haze_steps_cap.map_or(steps, |cap| steps.min(cap)),
            budget
                .haze_resolution_cap
                .map_or(resolution, |cap| resolution.min(cap)),
        )
    }

    #[must_use]
    pub fn pixel_budget(self) -> Option<f64> {
        crate::quality::QualityBudget::of(self).pixel_budget
    }

    #[must_use]
    pub fn frame_rate(self) -> f32 {
        crate::quality::QualityBudget::of(self).frame_rate
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DebugView {
    /// Lit PBR surfaces plus fixture haze through the AgX display transform.
    #[default]
    Pbr,
    /// Linear base colour after factor and sRGB texture decode.
    BaseColor,
    /// Final world-space shading normal, remapped to zero-to-one.
    Normals,
    /// Metallic factor after the linear metallic-roughness map.
    Metallic,
    /// Perceptual roughness after the linear metallic-roughness map.
    Roughness,
    /// Directional shadow visibility.
    Shadow,
    /// Full-resolution scene depth.
    Depth,
    /// Fixture volumetric accumulation without opaque surfaces.
    VolumetricAccumulation,
    /// The haze itself: its density along each ray, as a heat map over a
    /// dimmed scene. Magenta where no haze is simulated.
    HazeDensity,
}

impl DebugView {
    /// Numeric shader selector shared by the scene and composite passes.
    #[must_use]
    pub const fn shader_code(self) -> u32 {
        match self {
            Self::Pbr => 0,
            Self::BaseColor => 1,
            Self::Normals => 2,
            Self::Metallic => 3,
            Self::Roughness => 4,
            Self::Shadow => 5,
            Self::Depth => 6,
            Self::VolumetricAccumulation => 7,
            Self::HazeDensity => 8,
        }
    }
}

/// [`Self::NEUTRAL`] is the single-pass picture every tracked image was
/// captured with: fixed exposure, AgX, nothing added. Anything else runs the
/// post chain in `post.rs`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Look {
    pub tone: ToneCurve,
    pub exposure: Exposure,
    /// The lens the stage is seen through; none draws no glare.
    pub glare: Option<Lens>,
    /// What a video camera adds: sensor noise and a hand on the camera.
    /// Absent in a look stored before it existed, which means off.
    #[serde(default)]
    pub footage: Footage,
    /// Absent in a look stored before it existed.
    #[serde(default)]
    pub optics: Optics,
}

impl Look {
    /// A look as settings store it, or the stage default when there is none
    /// or it no longer parses (an older build's shape, a hand-edited row).
    #[must_use]
    pub fn stored(json: &str) -> Self {
        serde_json::from_str(json).unwrap_or(Self::STAGE)
    }

    /// Fixed exposure, AgX, no glare: the look before the post chain existed.
    pub const NEUTRAL: Self = Self {
        tone: ToneCurve::Agx,
        exposure: Exposure {
            metering: Metering::Manual,
            compensation: 0.0,
            ev100: crate::photometry::EV100_AT_METER_LUX,
        },
        glare: None,
        footage: Footage::OFF,
        optics: Optics::DEFAULT,
    };

    /// The live stage's default: the room as an eye standing in it sees it,
    /// with a punchier curve.
    pub const STAGE: Self = Self {
        tone: ToneCurve::AgxPunchy,
        exposure: Exposure::STAGE,
        glare: Some(Lens::Eye),
        footage: Footage::OFF,
        optics: Optics::DEFAULT,
    };

    /// Whether this look needs the post chain rather than the single
    /// composite pass. Footage settings count only while footage is on: the
    /// noise lives in the post chain. Of the optics only a focus does: the
    /// rest shape what the chain is there for.
    #[must_use]
    pub fn needs_post(&self) -> bool {
        self.footage.enabled
            || self.optics.focus != Focus::Everything
            || Self {
                footage: Footage::OFF,
                optics: Optics::DEFAULT,
                ..*self
            } != Self::NEUTRAL
    }
}

impl Default for Look {
    fn default() -> Self {
        Self::NEUTRAL
    }
}

/// The display transform. All three keep scene-linear 1.0 near the same
/// display value; they differ in contrast and in how colour goes to white.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ToneCurve {
    /// three's AgX: soft contrast, bright colours go to white.
    #[default]
    Agx,
    /// AgX with Blender's "Punchy" look: more contrast and saturation.
    AgxPunchy,
    /// Narkowicz's fit of the ACES filmic curve, per channel: hard contrast,
    /// saturated colours stay saturated.
    Aces,
}

impl ToneCurve {
    /// Shader selector, shared with `tone.wgsl`.
    #[must_use]
    pub const fn shader_code(self) -> u32 {
        match self {
            Self::Agx => 0,
            Self::AgxPunchy => 1,
            Self::Aces => 2,
        }
    }
}

/// How the exposure is set, as the eye or camera looking at the stage
/// sets it (`post.rs`). 0 stops is the photometric exposure for a room lit
/// to [`crate::photometry::METER_LUX`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Exposure {
    pub metering: Metering,
    /// Stops added to what the eye or the camera's meter settles on,
    /// within [`Self::COMPENSATION`]. Manual exposure takes none.
    pub compensation: f32,
    /// The exposure value at ISO 100 that manual exposure holds: what a
    /// photographer dials as aperture and shutter, within [`Self::EV100`].
    pub ev100: f32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Metering {
    /// An eye: it adapts part of the way, so a bright room still looks
    /// bright and a dark one dark.
    #[default]
    Eye,
    /// A video camera's auto exposure: centre weighted, brings what it
    /// meters to middle grey, within the exposures a camera can reach.
    Camera,
    Manual,
}

impl Metering {
    /// Every choice, in the order they are offered.
    pub const ALL: [Self; 3] = [Self::Eye, Self::Camera, Self::Manual];
}

impl Exposure {
    pub const STAGE: Self = Self {
        metering: Metering::Eye,
        compensation: 0.0,
        ev100: crate::photometry::EV100_AT_METER_LUX,
    };
    /// The compensation a meter takes, stops: a photographer's ±2.
    pub const COMPENSATION: std::ops::RangeInclusive<f32> = -2.0..=2.0;
    /// The exposure values manual exposure offers: a f/1.4 lens at 1/30 s
    /// and ISO 12,800 (−1) to f/16 at 1/1,000 s and ISO 100 (18), from a
    /// blacked-out house to a stage in sun.
    pub const EV100: std::ops::RangeInclusive<f32> = -1.0..=18.0;

    /// The exposure a frame is drawn at while nothing is metered, in stops.
    #[must_use]
    pub fn fixed(self) -> f32 {
        crate::photometry::stops_for_ev100(self.ev100)
    }

    /// Switch to `metering`. Manual starts at `metered`, the exposure the
    /// picture has now in stops, so the picture does not jump.
    #[must_use]
    pub fn metered_by(self, metering: Metering, metered: f32) -> Self {
        let ev100 = if metering == Metering::Manual && self.metering != Metering::Manual {
            crate::photometry::ev100_for_stops(metered)
                .clamp(*Self::EV100.start(), *Self::EV100.end())
        } else {
            self.ev100
        };
        Self {
            metering,
            ev100,
            ..self
        }
    }
}

/// On, the sensor adds noise and the camera is held by hand and shaken by the
/// bass. See `footage.rs`. A look saved when the footage look also had a
/// shutter angle and a rolling readout still loads; those keys are ignored.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Footage {
    pub enabled: bool,
    /// Sensor noise, 0..=1: 1 is what the sensor records ([`Lens::sensor`]),
    /// and less is what the camera's noise reduction leaves of it.
    pub noise: f32,
    /// Handheld sway, 0..=1: 1 is about half a degree.
    pub handheld: f32,
    /// Shake driven by the track's bass, 0..=1.
    pub bass: f32,
}

impl Footage {
    /// Footage off, with the settings it turns on with.
    pub const OFF: Self = Self {
        enabled: false,
        noise: 0.3,
        handheld: 0.3,
        bass: 0.0,
    };

    #[must_use]
    pub fn sanitized(self) -> Self {
        let clamp = |value: f32, range: std::ops::RangeInclusive<f32>, fallback: f32| {
            if value.is_finite() {
                value.clamp(*range.start(), *range.end())
            } else {
                fallback
            }
        };
        Self {
            enabled: self.enabled,
            noise: clamp(self.noise, 0.0..=1.0, 0.0),
            handheld: clamp(self.handheld, 0.0..=1.0, 0.0),
            bass: clamp(self.bass, 0.0..=1.0, 0.0),
        }
    }
}

impl Default for Footage {
    fn default() -> Self {
        Self::OFF
    }
}

/// The lens the stage is seen through, which spreads every light into the
/// glare round it (`psf.rs`): the veil the lens scatters and the
/// diffraction pattern of its aperture with its defects, at their physical
/// strength. Added after the tone curve, so full white stays white and the
/// halo spreads past it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Lens {
    /// The eye: its veil, and a corona of fine radial streaks from the
    /// lens's ciliary fibres.
    #[default]
    Eye,
    /// A cinema lens: an iris of nine rounded blades with dust and
    /// scratches, eighteen thin rays over a faint veil.
    Cinema,
    /// A phone camera: a small round aperture behind a cover glass that is
    /// seldom clean, a soft halo over a strong veil and no rays.
    Phone,
}

impl Lens {
    /// Every lens, in the order they are offered.
    pub const ALL: [Self; 3] = [Self::Eye, Self::Cinema, Self::Phone];

    /// The sensor behind the lens: a phone's main camera has its own, and the
    /// rest are seen on full frame.
    #[must_use]
    pub const fn sensor(self) -> Sensor {
        match self {
            Self::Phone => Sensor {
                width_mm: 9.8,
                height_mm: 7.3,
                photosites: 12.0e6,
            },
            Self::Eye | Self::Cinema => Sensor {
                width_mm: 36.0,
                height_mm: 24.0,
                photosites: 24.0e6,
            },
        }
    }
}

/// What a lens throws its picture on. A small one gathers less light, so its
/// picture is noisier, and more of it is in focus.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sensor {
    pub width_mm: f32,
    pub height_mm: f32,
    /// As it is read: a phone's four to a pixel.
    pub photosites: f32,
}

/// The settings of the lens itself, as a photographer sets them.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Optics {
    /// The focal length on full frame that sees as much, millimetres: how
    /// photographers name a field of view, whatever the sensor.
    pub focal_mm: f32,
    /// The aperture's f-number: how much light the camera gathers, and with
    /// it how far into the dark it can expose, how noisy that is, and how
    /// fast what is out of focus blurs.
    pub f_stop: f32,
    pub focus: Focus,
    /// Where [`Focus::Manual`] is set, metres.
    pub focus_m: f32,
}

/// What the lens is focused on. The blur of the rest is the size its aperture
/// makes it (`lens_blur.rs`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Focus {
    /// All of it, as through a pinhole.
    #[default]
    Everything,
    /// The nearest thing in the middle of the picture, as a camera finds it.
    Auto,
    Manual,
}

impl Focus {
    /// Every choice, in the order they are offered.
    pub const ALL: [Self; 3] = [Self::Everything, Self::Auto, Self::Manual];
}

impl Optics {
    /// A fast wide lens, as a phone's main camera and a show film's first.
    pub const DEFAULT: Self = Self {
        focal_mm: 26.0,
        f_stop: 1.8,
        focus: Focus::Everything,
        focus_m: 10.0,
    };
    pub const FOCAL_MM: std::ops::RangeInclusive<f32> = 12.0..=200.0;
    pub const F_STOP: std::ops::RangeInclusive<f32> = 1.2..=22.0;
    pub const FOCUS_M: std::ops::RangeInclusive<f32> = 0.3..=100.0;
    /// Half a full-frame picture's height, millimetres.
    const HALF_FRAME_MM: f32 = 12.0;

    #[must_use]
    pub fn sanitized(self) -> Self {
        let clamp = |value: f32, range: std::ops::RangeInclusive<f32>, fallback: f32| {
            if value.is_finite() {
                value.clamp(*range.start(), *range.end())
            } else {
                fallback
            }
        };
        Self {
            focal_mm: clamp(self.focal_mm, Self::FOCAL_MM, Self::DEFAULT.focal_mm),
            f_stop: clamp(self.f_stop, Self::F_STOP, Self::DEFAULT.f_stop),
            focus: self.focus,
            focus_m: clamp(self.focus_m, Self::FOCUS_M, Self::DEFAULT.focus_m),
        }
    }

    /// The vertical field of view this lens has.
    #[must_use]
    pub fn fov_y_deg(self) -> f32 {
        2.0 * (Self::HALF_FRAME_MM / self.sanitized().focal_mm)
            .atan()
            .to_degrees()
    }

    /// The lens that has a vertical field of view of `fov_y_deg`.
    #[must_use]
    pub fn focal_mm_for(fov_y_deg: f32) -> f32 {
        Self::HALF_FRAME_MM / (0.5 * fov_y_deg.to_radians()).tan()
    }
}

impl Default for Optics {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Scene-wide background and ambient contribution, in linear RGB.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Environment {
    /// Linear RGB clear colour behind the scene.
    pub background: [f32; 3],
    /// Linear RGB ambient-light colour.
    pub ambient_color: [f32; 3],
    /// Scalar ambient strength. Zero disables ambient light without changing
    /// the background.
    pub ambient_intensity: f32,
    /// Optional HDR image-based light. When absent, `ambient_color` and
    /// `ambient_intensity` remain the complete indirect-light fallback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probe: Option<EnvironmentProbe>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvironmentProbe {
    /// Path relative to the renderer asset library root.
    pub asset: String,
    /// Scalar multiplier on both diffuse and specular image-based light.
    pub intensity: f32,
    /// Rotation around world Z, in degrees.
    pub rotation_deg: f32,
    pub visible: bool,
}

impl Environment {
    pub const DARK: Self = Self {
        background: [0.0; 3],
        ambient_color: [1.0; 3],
        ambient_intensity: 0.0,
        probe: None,
    };

    /// The ambient term is the **fill**, not the key: it multiplies albedo, and
    /// the staging props are near-black, so on its own it cannot make one
    /// legible. Measured on `stage-builder`, taking the ambient from 0.45 to
    /// 2.0 moved a vertical deck face from 5.3 to 5.7 mean luma out of 255.
    /// What lifts the room is [`DirectionalLight::EDITOR`]; this is what keeps
    /// the faces turned away from it from going to nothing.
    pub const EDITOR: Self = Self {
        // Linear form of the old sRGB `#191919` clear colour.
        background: [0.009_721_217; 3],
        ambient_color: [1.0; 3],
        ambient_intensity: 0.45,
        probe: None,
    };
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HazeSettings {
    pub enabled: bool,
    /// Equiangular samples per beam.
    pub steps: u32,
    /// Render-target scale; one is native output resolution.
    pub resolution: f32,
    /// Mean density, independent of hazer fixtures.
    pub density: f32,
    #[serde(default)]
    pub appearance: HazeAppearance,
}

/// One directional light. Direction points from the scene toward the light and
/// is normalized at the renderer boundary.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectionalLight {
    /// World-space direction from a shaded point toward the light.
    pub direction: [f32; 3],
    /// Linear RGB light colour.
    pub color: [f32; 3],
    /// Scalar illuminance used by the renderer's relative-lighting model.
    pub intensity: f32,
    pub shadows: bool,
    /// Radius of the deterministic shadow filter in shadow-map texels.
    /// Zero is a single hard comparison; values up to three widen the penumbra.
    #[serde(default = "default_shadow_softness")]
    pub shadow_softness: f32,
}

const fn default_shadow_softness() -> f32 {
    1.0
}

impl DirectionalLight {
    /// Bright, because it is doing the whole job. A stage is built out of black
    /// steel and black ply, and a key at show level leaves them **darker than
    /// the floor they stand on** — measured on `stage-builder` at intensity
    /// 1.4: deck 5.6, floor 9.1, out of 255. That is the wrong picture for a
    /// page whose subject is where a truss goes, and it is not an ambient
    /// problem ([`Environment::EDITOR`] carries that measurement). At this
    /// level the same deck reads 32.6 against a 44.8 floor and casts a shadow
    /// that says where it is standing.
    pub const EDITOR: Self = Self {
        // `world_from_three([8, 12, 6])` from the original renderer.
        direction: [8.0, -6.0, 12.0],
        color: [1.0; 3],
        intensity: 6.0,
        shadows: true,
        shadow_softness: 1.0,
    };
}

impl RenderSettings {
    /// Whether the haze moves on its own, so a still camera on a paused
    /// show still needs new frames: at a quality that simulates it the air
    /// never stops (`haze_sim.rs`), and a frame that waited would find the
    /// simulation a jump behind and start it over; at one that does not, the
    /// procedural clouds outdoors drift with the wind and turn over with the
    /// turbulence.
    #[must_use]
    pub fn haze_moves(&self) -> bool {
        if !self.haze.enabled || !(self.haze.density > 0.0) {
            return false;
        }
        let simulated = crate::quality::QualityBudget::of(self.quality)
            .haze_sim
            .is_some();
        let outdoors = self.sky.is_some() && self.walls().is_none();
        let appearance = self.haze.appearance;
        simulated
            || outdoors
                && appearance.cloudiness > 0.0
                && (appearance.wind_speed > 0.0 || appearance.turbulence > 0.0)
    }

    /// Interactive dark-stage defaults. Haze stays independently enabled.
    #[must_use]
    pub const fn dark_stage(fov: f32, haze_resolution: f32) -> Self {
        Self {
            environment: Environment::DARK,
            haze: HazeSettings {
                appearance: HazeAppearance::DEFAULT,
                enabled: true,
                steps: 8,
                resolution: haze_resolution,
                density: 0.24,
            },
            sun: None,
            show_grid: false,
            show_floor: true,
            show_cables: true,
            show_gizmos: true,
            house: None,
            room: None,
            wall_shade: luma_scene::venue::WALL_SHADE,
            sky: None,
            debug_view: DebugView::Pbr,
            look: Look::NEUTRAL,
            fixture_surface_lighting: true,
            fixture_shadows: true,
            geometry_shadows: false,
            cluster_debug: false,
            bounce: BounceView::ON,
            fov,
            quality: Quality::High,
            golden_shadow_eye: None,
        }
    }

    /// Not a room, and deliberately without a [`house`](Self::house): the
    /// subject is a piece on nothing, and hanging a house rig over it would
    /// light a ceiling that does not exist. A *room* is lit by its venue's own
    /// environment; see [`Self::room`].
    #[must_use]
    pub const fn object_lit(fov: f32, haze_resolution: f32) -> Self {
        Self {
            environment: Environment::EDITOR,
            haze: HazeSettings {
                appearance: HazeAppearance::DEFAULT,
                enabled: true,
                steps: 8,
                resolution: haze_resolution,
                density: 0.24,
            },
            sun: Some(DirectionalLight::EDITOR),
            show_grid: true,
            show_floor: true,
            show_cables: true,
            show_gizmos: true,
            house: None,
            room: None,
            wall_shade: luma_scene::venue::WALL_SHADE,
            sky: None,
            debug_view: DebugView::Pbr,
            look: Look::NEUTRAL,
            fixture_surface_lighting: true,
            fixture_shadows: true,
            geometry_shadows: false,
            cluster_debug: false,
            bounce: BounceView::ON,
            fov,
            quality: Quality::High,
            golden_shadow_eye: None,
        }
    }

    /// The one preset a venue is ever drawn under, offscreen and live alike.
    /// `environment` and `sun` come straight out of [`crate::house::fill`], so
    /// there is no second opinion about what an environment means; the frame
    /// builder reads [`Self::house`] back to hang the lamps once it knows the
    /// room's bounds.
    ///
    /// Indoors, the house downlights provide the direct light, with a small
    /// ambient approximation for room bounce. There is no directional key.
    ///
    /// Its camera is fixed at the exposure for a lit room under no sky. Under
    /// one it meters ([`Metering::Camera`]): the sky is at its real
    /// brightness, and from a starlit night to noon, or from a field into the
    /// building on it, is more stops than one exposure holds.
    ///
    /// `haze` is the room's own atmosphere, for the same reason `environment`
    /// is: both are venue truth, and a venue is only ever drawn under this
    /// preset. `haze_resolution` stays a separate argument because it is the
    /// caller's cost budget, not the venue's look — see [`VenueHaze`].
    #[must_use]
    pub fn room(
        environment: VenueEnvironment,
        haze: VenueHaze,
        fov: f32,
        haze_resolution: f32,
    ) -> Self {
        let fill = crate::house::fill(environment);
        let haze = haze.sanitized();
        Self {
            environment: fill.environment,
            haze: HazeSettings {
                appearance: haze.appearance,
                enabled: haze.enabled,
                steps: 8,
                resolution: haze_resolution,
                density: haze.density,
            },
            sun: fill.sun,
            show_grid: true,
            show_floor: true,
            show_cables: true,
            show_gizmos: true,
            house: Some(environment),
            room: None,
            wall_shade: luma_scene::venue::WALL_SHADE,
            sky: fill.sky,
            debug_view: DebugView::Pbr,
            look: if environment.has_sky() {
                Look {
                    exposure: Exposure {
                        metering: Metering::Camera,
                        ..Look::NEUTRAL.exposure
                    },
                    ..Look::NEUTRAL
                }
            } else {
                Look::NEUTRAL
            },
            fixture_surface_lighting: true,
            fixture_shadows: true,
            geometry_shadows: false,
            cluster_debug: false,
            bounce: BounceView::default(),
            fov,
            quality: Quality::High,
            golden_shadow_eye: None,
        }
    }
}

/// The checked-in golden catalogue predates the independent environment
/// contract. Keep that compatibility at this file boundary; every caller and
/// every newly serialized descriptor sees only [`RenderSettings`].
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RenderSettingsWire {
    #[serde(default)]
    environment: Option<Environment>,
    #[serde(default)]
    haze: Option<HazeSettings>,
    #[serde(default)]
    sun: Option<DirectionalLight>,
    #[serde(default)]
    show_grid: Option<bool>,
    #[serde(default)]
    show_cables: Option<bool>,
    #[serde(default)]
    show_gizmos: Option<bool>,
    #[serde(default)]
    house: Option<VenueEnvironment>,
    #[serde(default)]
    room: Option<[f32; 3]>,
    #[serde(default)]
    wall_shade: Option<f32>,
    #[serde(default)]
    sky: Option<SkyParams>,
    #[serde(default)]
    debug_view: DebugView,
    #[serde(default)]
    look: Option<Look>,
    #[serde(default)]
    fixture_surface_lighting: Option<bool>,
    #[serde(default)]
    fixture_shadows: Option<bool>,
    #[serde(default)]
    geometry_shadows: bool,
    #[serde(default)]
    cluster_debug: bool,
    fov: f32,
    #[serde(default)]
    quality: Quality,
    #[serde(default)]
    dark_stage: Option<bool>,
    #[serde(default)]
    volumetric_haze: Option<bool>,
    #[serde(default)]
    haze_steps: Option<u32>,
    #[serde(default)]
    haze_resolution: Option<f32>,
    #[serde(default)]
    haze_density: Option<f32>,
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_default_wall_shade(shade: &f32) -> bool {
    *shade == luma_scene::venue::WALL_SHADE
}

impl RenderSettings {
    /// The room's size when it has walls to draw: a house with a size. Open
    /// air has no walls, whatever size the venue was given while it was one.
    #[must_use]
    pub fn walls(&self) -> Option<[f32; 3]> {
        self.room
            .filter(|_| self.house.is_some_and(VenueEnvironment::has_house))
    }
}

impl<'de> Deserialize<'de> for RenderSettings {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let wire = RenderSettingsWire::deserialize(deserializer)?;
        if let Some(environment) = wire.environment {
            return Ok(Self {
                environment,
                haze: wire.haze.ok_or_else(|| D::Error::missing_field("haze"))?,
                sun: wire.sun,
                show_grid: wire.show_grid.unwrap_or(false),
                show_floor: true,
                // The tracked contract images predate rigging cables and are
                // about materials and beams, not about rooms. Absent means off
                // at this boundary, on in every constructor — the same split
                // `fixture_surface_lighting` is held at, for the same reason.
                show_cables: wire.show_cables.unwrap_or(false),
                // Same split, same reason: the compass is chrome, and the
                // tracked images predate it.
                show_gizmos: wire.show_gizmos.unwrap_or(false),
                // Absent means "not a room", exactly as it does in
                // `object_lit`. The tracked contract captures predate venue
                // environments and are about materials and beams; a house hung
                // over them would rewrite all nineteen.
                house: wire.house,
                room: wire.room,
                wall_shade: wire.wall_shade.unwrap_or(luma_scene::venue::WALL_SHADE),
                // Absent means no atmosphere, which is what every tracked
                // contract image was captured under.
                sky: wire.sky,
                debug_view: wire.debug_view,
                // Absent means the camera every tracked image was captured
                // with.
                look: wire.look.unwrap_or(Look::NEUTRAL),
                // Absent means the constructors' default, which is on — only
                // the golden catalogue branch below pins it off, and that pin
                // has its own justification.
                fixture_surface_lighting: wire.fixture_surface_lighting.unwrap_or(true),
                fixture_shadows: wire.fixture_shadows.unwrap_or(true),
                geometry_shadows: wire.geometry_shadows,
                cluster_debug: wire.cluster_debug,
                bounce: BounceView::default(),
                fov: wire.fov,
                quality: wire.quality,
                golden_shadow_eye: None,
            });
        }

        let dark = wire
            .dark_stage
            .ok_or_else(|| D::Error::missing_field("environment"))?;
        let mut settings = if dark {
            Self::dark_stage(wire.fov, wire.haze_resolution.unwrap_or(1.0))
        } else {
            Self::object_lit(wire.fov, wire.haze_resolution.unwrap_or(1.0))
        };
        settings.haze.enabled = wire.volumetric_haze.unwrap_or(false) && dark;
        settings.haze.steps = wire.haze_steps.unwrap_or(8);
        settings.haze.density = wire.haze_density.unwrap_or(0.0);
        settings.debug_view = wire.debug_view;
        settings.look = wire.look.unwrap_or(Look::NEUTRAL);
        // The golden catalogue predates surface fixture lighting. Keeping it
        // off here preserves those captured inputs; every interactive preset
        // enables the path.
        settings.show_cables = wire.show_cables.unwrap_or(false);
        settings.show_gizmos = wire.show_gizmos.unwrap_or(false);
        settings.sky = wire.sky;
        settings.fixture_surface_lighting = wire.fixture_surface_lighting.unwrap_or(false);
        settings.fixture_shadows = wire.fixture_shadows.unwrap_or(false);
        settings.geometry_shadows = wire.geometry_shadows;
        settings.cluster_debug = wire.cluster_debug;
        settings.golden_shadow_eye = (!dark).then_some(DirectionalLight::EDITOR.direction);
        Ok(settings)
    }
}

/// Z-up data space; `pos[2]` is height, rotations are Euler XYZ radians.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Fixture {
    /// Venue-unique id; primitive keys are `"<id>:<head>"`.
    pub id: String,
    pub fixture_path: String,
    pub mode_name: String,
    pub pos: [f32; 3],
    /// Euler XYZ rotation.
    pub rot: [f32; 3],
    /// The placed fixture's own aim off its mount, `[pan, tilt]` radians.
    /// `rot` already carries it; the renderer reads it only to put a
    /// hand-set tilt on the bracket's joint, so the bracket stays on the
    /// clamp and the head leans in it.
    #[serde(default)]
    pub aim: [f32; 2],
}

/// One field, not a path plus an optional override: a piece is authored art or
/// it is generated, and a schema that can say both at once needs a precedence
/// rule nobody can see. Serialized flat into [`Piece`], so an authored piece is
/// still `{"meshPath": "..."}` and every existing scene file reads unchanged.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Geometry {
    /// Path under `resources/meshes/`.
    MeshPath(String),
    Procedural(Procedural),
    /// Several authored meshes bolted together, named by the catalog id of the
    /// assembly that lists them. A *reference*, like `MeshPath`, rather than an
    /// inlined part list: the parts are catalog-fixed, not per-node, so
    /// copying them into every scene description would be a second copy to
    /// keep true.
    Assembly(String),
    Model(Model),
    /// A fixture without a definition or a model of its own.
    MissingFixture {},
}

/// One orange box shared by the viewport and offscreen renders.
pub static MISSING_FIXTURE: std::sync::LazyLock<Arc<Glb>> = std::sync::LazyLock::new(|| {
    use glam::Vec3;
    use luma_scene::mesh::{box_mesh, Material};
    let material = Material {
        base_color: Vec3::new(0.8, 0.25, 0.0),
        emissive: Vec3::new(0.2, 0.06, 0.0),
        ..Material::default()
    };
    Arc::new(Glb::solid(box_mesh(Vec3::splat(0.3)), material))
});

/// A venue's own model. The decoded mesh travels with the scene description
/// rather than through the [`crate::assets::Library`]: only whoever may read the
/// venue can get it, and it is dropped with the scene.
#[derive(Clone, Deserialize, Serialize)]
pub struct Model {
    #[serde(rename = "hash")]
    pub file: FileHash,
    #[serde(default, skip_serializing_if = "Placement::is_identity")]
    pub(crate) placement: Placement,
    /// `None` until it is loaded, and when it cannot be: the piece then draws
    /// nothing.
    #[serde(skip)]
    pub(crate) glb: Option<Arc<Glb>>,
    #[serde(skip)]
    measured: std::sync::OnceLock<luma_scene::Aabb>,
}

impl Model {
    #[must_use]
    pub fn new(model: ModelRef, glb: Option<Arc<Glb>>) -> Self {
        Self {
            file: model.file,
            placement: model.placement,
            glb,
            measured: Default::default(),
        }
    }

    pub fn load(&mut self, glb: Option<Arc<Glb>>) {
        self.glb = glb;
        self.measured.take();
    }

    /// A rotated or sheared mesh need not reach the corners of its old box.
    /// Measure the vertices once in the piece's frame.
    #[must_use]
    pub fn bounds(&self) -> Option<luma_scene::Aabb> {
        let glb = self.glb.as_ref()?;
        Some(*self.measured.get_or_init(|| {
            let (min, max) = if self.placement.is_identity() {
                glb.bounds()
            } else {
                glb.measure(self.placement.matrix())
            };
            luma_scene::Aabb::new(min, max)
        }))
    }

    /// Scale uniformly about the bottom centre. Both extrema follow the
    /// same positive scale, so a drag never needs another vertex walk.
    pub fn resize(&mut self, dimension: Dimension, metres: f64) -> Option<Placement> {
        if !MODEL_SIZE_M.contains(&metres) {
            return None;
        }
        let bounds = self.bounds()?;
        let factor = (metres / dimension.of(&bounds)?) as f32;
        let foot = bounds.center().with_y(bounds.min.y);
        self.placement = self.placement.resized(factor, foot)?;
        let scale = |p| foot + (p - foot) * factor;
        self.measured = luma_scene::Aabb::new(scale(bounds.min), scale(bounds.max)).into();
        Some(self.placement)
    }
}

/// Equal when they draw the same: the file says which bytes, and a loaded
/// model differs from one that draws nothing.
impl PartialEq for Model {
    fn eq(&self, other: &Self) -> bool {
        (&self.file, self.placement, self.glb.is_some())
            == (&other.file, other.placement, other.glb.is_some())
    }
}

impl std::fmt::Debug for Model {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Model({})", self.file)
    }
}

impl Geometry {
    pub fn mesh(path: impl Into<String>) -> Self {
        Self::MeshPath(path.into())
    }

    /// A model starts out unloaded.
    ///
    /// A node whose `catalog_ref` names no asset — a row from an older or newer
    /// catalog than this build's, or a typo in an AI-authored venue — never gets
    /// here, so it draws nothing, exactly as it has no sockets to host by and no
    /// box to collide by; the resolver reports it as `Warning::UnknownCatalogRef`,
    /// which is what tells the operator why. Guessing a mesh path from the ref
    /// instead would send the frame builder after a GLB that is not there, and one
    /// missing asset fails the whole frame rather than the one piece.
    ///
    /// `None` for an audience area, which is a place and not a thing.
    #[must_use]
    pub fn of(asset: AssetRef, params: &luma_scene::venue::Params) -> Option<Self> {
        use luma_scene::catalog::{node_params, Geometry as Catalogued};
        let piece = match asset {
            AssetRef::Model(model) => return Some(Self::Model(Model::new(model, None))),
            AssetRef::Catalog(piece) => piece,
            AssetRef::Audience => return None,
        };
        Some(match piece.geometry {
            Catalogued::Mesh { path } => Self::mesh(path),
            Catalogued::Procedural(family) => Self::Procedural(node_params(family, params)),
            // An assembly is named, not pathed: its parts are looked up by id.
            Catalogued::Assembly(_) => Self::Assembly(piece.id.to_string()),
        })
    }

    #[must_use]
    pub fn parts(&self) -> &'static [luma_scene::catalog::Part] {
        match self {
            Self::Assembly(id) => {
                luma_scene::catalog::piece(id).map_or(&[], |piece| piece.geometry.parts())
            }
            _ => &[],
        }
    }
}

/// A stage piece, in the same Z-up data space as [`Fixture`].
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Piece {
    pub id: String,
    #[serde(flatten)]
    pub geometry: Geometry,
    /// The venue's own vocabulary for what this is: `truss`, `stand`, `floor`,
    /// `guardrail`, `speaker`, `cdj`, `mixer`. Read only by
    /// [`Piece::is_floor`]; the renderer draws every piece the same way.
    /// Absent in the golden catalogue, which predates it.
    #[serde(default)]
    pub kind: String,
    pub pos: [f32; 3],
    /// Euler XYZ rotation.
    pub rot: [f32; 3],
    pub scale: f32,
}

impl Piece {
    /// The stage camera pivots on the rig before a floor.
    #[must_use]
    pub fn is_floor(&self) -> bool {
        self.kind == "floor"
    }

    /// An authored piece's real size is in its mesh, which is loaded
    /// asynchronously and is not part of a scene description, so its uniform
    /// scale stands in. A generated one has no such excuse — its span *is* the
    /// parameter — and a twelve-metre truss framed as a one-metre box is the
    /// whole rig off-screen.
    #[must_use]
    pub fn framing_half_extent(&self) -> f32 {
        match &self.geometry {
            Geometry::MissingFixture {} => self.scale.abs() * 0.15,
            Geometry::MeshPath(_) | Geometry::Model(_) => self.scale.abs().max(0.25),
            Geometry::Procedural(p) => self.scale.abs() * p.half_extent_m(),
            // An assembly's parts are catalog-fixed, so unlike a lone mesh its
            // real size is knowable without loading anything: the widest part
            // offset plus a part's own reach. A booth framed as a 0.25 m box
            // would sit half out of shot.
            Geometry::Assembly(_) => {
                self.scale.abs() * luma_scene::catalog::assembly_half_extent(self.geometry.parts())
            }
        }
    }
}

/// One head's evaluated state. Mirrors the eval engine's `PrimitiveState`
/// minus `speed`, which only gates mesh articulation the goldens freeze.
#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
pub struct PrimitiveState {
    /// 0..1 intensity.
    pub dimmer: f32,
    /// Linear RGB.
    pub color: [f32; 3],
    /// 0..1 rate, not a boolean: `strobe.rs` turns it into flashes on the
    /// frame's free-running clock.
    pub strobe: f32,
    /// `[pan_deg, tilt_deg]`.
    pub position: [f32; 2],
    /// Procedural gobo selector: 0 open, 1 radial spokes, 2 breakup grid.
    #[serde(default)]
    pub gobo: u32,
    /// Gobo rotation in radians around the beam axis.
    #[serde(default)]
    pub gobo_rotation: f32,
}

impl Catalogue {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let bytes = std::fs::read(path)?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    #[must_use]
    pub fn frame_size(&self) -> (u32, u32) {
        let s = self.device_scale_factor;
        (
            (self.viewport.width as f32 * s).round() as u32,
            (self.viewport.height as f32 * s).round() as u32,
        )
    }
}

impl Scene {
    /// The rule lives in [`luma_scene::Framing`]; this is the one place the
    /// scene's data-space geometry is brought into world space for it, so the
    /// desktop viewport and an offscreen `render(view=…)` frame the same rig
    /// the same way.
    ///
    /// Every fixture contributes a [`luma_scene::Beam`] — the head and where
    /// its light goes at the state this scene pins. The definitions are what
    /// says *which way* that is (see [`beam_direction`](luma_scene::luminaire::beam_direction)):
    /// a pixel bar fires along its own length and a hazer not at all, and a
    /// framing that assumed every fixture was a mover put a club's extent six
    /// metres wider than its rig. Every authored piece contributes its bounds:
    /// construction inspection must also show decks, speakers and guardrails.
    /// The renderer's unbounded ground plane is not an authored piece.
    ///
    /// Generated pieces and loaded models use their actual local bounds
    /// transformed by the same pose as the renderer. Catalog meshes retain an approximate standing box:
    /// their assets load asynchronously and are not in a scene description.
    #[must_use]
    pub fn framing(&self, definitions: &BTreeMap<String, Definition>) -> luma_scene::Framing {
        luma_scene::Framing::of(
            self.fixtures.iter().map(|f| luma_scene::Beam {
                origin: luma_scene::coords::world_from_data(glam::Vec3::from(f.pos)),
                direction: luma_scene::luminaire::beam_direction(
                    definitions.get(&f.fixture_path),
                    f.rot,
                    self.primitive(&f.id, 0).map(|s| s.position),
                ),
            }),
            self.pieces.iter().map(piece_box),
        )
        .in_room(self.render.walls())
    }

    #[must_use]
    pub fn obstacles(&self) -> Vec<luma_scene::Aabb> {
        self.pieces
            .iter()
            .filter(|piece| !piece.is_floor())
            .map(piece_box)
            .filter(|bounds| !bounds.is_empty())
            .collect()
    }

    /// Every head and every piece — truss, decks, speakers, barriers — and
    /// nothing else: the room is everything the venue has put in it, so the
    /// house lights all of it. Unlike [`Self::framing`] this does not follow
    /// the beams out, because where the light *goes* is not where the room
    /// is. A venue with nothing in it returns [`luma_scene::Aabb::EMPTY`];
    /// [`crate::house::lamps`] turns that into a minimum room rather than
    /// refusing, since an empty venue is exactly the one an operator is about
    /// to start building in.
    ///
    /// A room with a size is that size, whatever is in it.
    #[must_use]
    pub fn room_bounds(&self) -> luma_scene::Aabb {
        if let Some([width, depth, height]) = self.render.walls() {
            let half = glam::Vec3::new(width / 2.0, depth / 2.0, 0.0);
            return luma_scene::Aabb::from_points([-half, half + glam::Vec3::Z * height]);
        }
        let mut bounds = luma_scene::Aabb::from_points(
            self.fixtures
                .iter()
                .map(|f| luma_scene::coords::world_from_data(glam::Vec3::from(f.pos))),
        );
        for piece in &self.pieces {
            bounds.union(&piece_box(piece));
        }
        bounds
    }

    /// The venue's own loaded models, each with where it stands in the world.
    pub(crate) fn models(&self) -> Vec<(Arc<Glb>, glam::Mat4)> {
        let to_world = glam::Mat4::from_mat3(luma_scene::coords::three_to_world_basis());
        self.pieces
            .iter()
            .filter_map(|piece| {
                let Geometry::Model(model) = &piece.geometry else {
                    return None;
                };
                let at = to_world
                    * luma_scene::coords::three_pose_from_data(piece.pos, piece.rot)
                    * glam::Mat4::from_scale(glam::Vec3::splat(piece.scale))
                    * model.placement.matrix();
                Some((Arc::clone(model.glb.as_ref()?), at))
            })
            .collect()
    }

    /// How high what is rigged reaches, metres: the lights and the structure,
    /// and not the venue's own models, which can be the building.
    pub(crate) fn rig_top(&self) -> f32 {
        let lights = self.fixtures.iter().map(|fixture| fixture.pos[2]);
        let structure = self
            .pieces
            .iter()
            .filter(|piece| !matches!(piece.geometry, Geometry::Model(_)))
            .map(|piece| piece_box(piece).max.z);
        lights.chain(structure).fold(0.0, f32::max)
    }

    #[must_use]
    pub fn primitive(&self, fixture_id: &str, head: usize) -> Option<PrimitiveState> {
        self.state.get(&format!("{fixture_id}:{head}")).copied()
    }
}

/// Generated geometry uses its measured local envelope and renderer pose.
/// Mesh-only scenes keep a standing-box estimate until their assets load.
/// Shared by camera framing and house-lighting bounds.
fn piece_box(piece: &Piece) -> luma_scene::Aabb {
    let mut placement = glam::Mat4::IDENTITY;
    let local = match &piece.geometry {
        Geometry::Procedural(params) => {
            let bounds = luma_scene::catalog::procedural_bounds(*params);
            Some((bounds.min.as_vec3(), bounds.max.as_vec3()))
        }
        Geometry::MissingFixture {} => Some(MISSING_FIXTURE.bounds()),
        Geometry::Model(model) => {
            placement = model.placement.matrix();
            model.glb.as_ref().map(|glb| glb.bounds())
        }
        Geometry::MeshPath(_) | Geometry::Assembly(_) => None,
    };
    if let Some((min, max)) = local {
        let transform = glam::Mat4::from_mat3(luma_scene::coords::three_to_world_basis())
            * luma_scene::coords::three_pose_from_data(piece.pos, piece.rot)
            * glam::Mat4::from_scale(glam::Vec3::splat(piece.scale))
            * placement;
        return luma_scene::Aabb::from_points(
            luma_scene::Aabb::new(min, max)
                .corners()
                .map(|point| transform.transform_point3(point)),
        );
    }
    let base = luma_scene::coords::world_from_data(glam::Vec3::from(piece.pos));
    let half = piece.framing_half_extent();
    luma_scene::Aabb::new(
        base - glam::Vec3::new(half, half, 0.0),
        base + glam::Vec3::splat(half),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_focal_length_is_a_field_of_view() {
        for focal_mm in [12.0, 26.0, 50.0, 200.0] {
            let lens = Optics {
                focal_mm,
                ..Optics::DEFAULT
            };
            let back = Optics::focal_mm_for(lens.fov_y_deg());
            assert!(
                (back - focal_mm).abs() < 1e-3 * focal_mm,
                "{focal_mm}: {back}"
            );
        }
    }

    #[test]
    fn a_look_stored_before_the_lens_had_settings_keeps_the_rest() {
        let mut stored = serde_json::to_value(Look {
            glare: Some(Lens::Phone),
            ..Look::STAGE
        })
        .unwrap();
        stored.as_object_mut().unwrap().remove("optics");
        let look = Look::stored(&stored.to_string());
        assert_eq!(look.glare, Some(Lens::Phone));
        assert_eq!(look.optics, Optics::DEFAULT);
    }

    #[test]
    fn sizing_a_diamond_measures_its_corners_and_keeps_its_foot() {
        use glam::{Mat4, Vec3};
        use luma_scene::mesh::box_mesh;

        // A diamond in the file, a two-metre square once placed. Turning
        // the diamond's bounding box back would measure four metres.
        let turn = Mat4::from_rotation_z(std::f32::consts::FRAC_PI_4);
        let mut glb = Glb::solid(box_mesh(Vec3::splat(2.0)), Default::default());
        glb.nodes[0].local = turn;
        let glb = Arc::new(glb);
        let reference = ModelRef {
            file: FileHash::of(b"diamond"),
            placement: Placement::new(turn.inverse()).unwrap(),
        };
        let mut model = Model::new(reference, Some(glb.clone()));
        let before = model.bounds().unwrap();
        assert!(before.size().abs_diff_eq(Vec3::splat(2.0), 1e-5));
        let placement = model.resize(Dimension::Width, 4.0).unwrap();
        let (lo, hi) = glb.measure(placement.matrix());
        assert!(lo.abs_diff_eq(Vec3::new(-2.0, -1.0, -2.0), 1e-5));
        assert!(hi.abs_diff_eq(Vec3::new(2.0, 3.0, 2.0), 1e-5));
        let preview = model.bounds().unwrap();
        assert!(preview.min.abs_diff_eq(lo, 1e-5) && preview.max.abs_diff_eq(hi, 1e-5));
    }

    #[test]
    fn manual_exposure_starts_where_the_meter_was() {
        let metered = Exposure {
            compensation: 0.5,
            ..Exposure::STAGE
        };
        let manual = metered.metered_by(Metering::Manual, 2.5);
        assert!((manual.fixed() - 2.5).abs() < 1e-4, "{manual:?}");
        // Choosing manual again does not move it.
        assert_eq!(manual.metered_by(Metering::Manual, -3.0), manual);
        let camera = manual.metered_by(Metering::Camera, 2.5);
        assert_eq!(camera.compensation, 0.5);
        assert_eq!(camera.metering, Metering::Camera);
    }

    #[test]
    fn a_stored_look_is_read_back_or_defaulted() {
        let mut look = Look::STAGE;
        look.tone = ToneCurve::Aces;
        look.exposure.compensation = -1.5;
        look.glare = Some(Lens::Phone);
        let json = serde_json::to_string(&look).unwrap();
        assert_eq!(Look::stored(&json), look);
        assert_eq!(Look::stored(""), Look::STAGE);
        let dials = r#"{"tone":"agxPunchy","exposure":{"auto":false,"ev":4.0,"held":5.2},"glare":{"strength":0.82,"threshold":5.34,"star":1.0,"style":"star"}}"#;
        assert_eq!(Look::stored(dials), Look::STAGE);
    }

    #[test]
    fn a_room_is_drawn_through_its_venues_haze() {
        let haze = VenueHaze {
            enabled: true,
            density: 0.11,
            appearance: HazeAppearance::DEFAULT,
        };
        let render = RenderSettings::room(VenueEnvironment::default(), haze, 50.0, 0.5);
        assert_eq!(render.haze.density, 0.11);
        assert!(render.haze.enabled);
        // The cost knob is the caller's, not the venue's.
        assert_eq!(render.haze.resolution, 0.5);
    }

    fn definitions() -> BTreeMap<String, Definition> {
        BTreeMap::from([(
            "lib:luma/mover".to_string(),
            Definition {
                built: None,
                imported: None,
                kind: "Moving Head".into(),
                modes: Vec::new(),
                physical: None,
            },
        )])
    }

    fn scene() -> Scene {
        Scene {
            id: "framing".into(),
            times: Vec::new(),
            camera: CameraPose {
                position: [0.0; 3],
                target: [0.0; 3],
            },
            editing: false,
            aim_arrows: false,
            render: RenderSettings::dark_stage(50.0, 1.0),
            selected_fixture_ids: Vec::new(),
            editor: Editor::default(),
            fixtures: (0..4)
                .map(|i| Fixture {
                    id: format!("fixture-{i}"),
                    fixture_path: "lib:luma/mover".into(),
                    mode_name: "Default".into(),
                    pos: [i as f32 * 0.8 - 1.2, 0.0, 3.0],
                    rot: [0.0; 3],
                    aim: [0.0; 2],
                })
                .collect(),
            pieces: vec![
                Piece {
                    id: "deck".into(),
                    geometry: Geometry::mesh("stage_lab/deck.glb"),
                    kind: "floor".into(),
                    pos: [0.0; 3],
                    rot: [0.0; 3],
                    scale: 1.0,
                },
                // Six metres out and irrelevant to the picture, the shape a
                // real venue's guardrails and speakers have.
                Piece {
                    id: "rail".into(),
                    geometry: Geometry::mesh("stage_lab/guardrail.glb"),
                    kind: "guardrail".into(),
                    pos: [6.0, 6.0, 0.0],
                    rot: [0.0; 3],
                    scale: 1.0,
                },
            ],
            state: BTreeMap::new(),
        }
    }

    #[test]
    fn beams_carry_the_box_down_to_the_floor() {
        let framing = scene().framing(&definitions());
        assert!(framing.floor_z().abs() < 1e-5, "{}", framing.floor_z());
        assert!((framing.bounds().min.z).abs() < 1e-5);
        let top = 3.0 + luma_scene::Framing::HEAD_RADIUS;
        assert!((framing.bounds().max.z - top).abs() < 1e-5, "{framing:?}");
    }

    /// `meshPath` is flattened, not nested: every scene file written before
    /// [`Geometry`] existed still reads, and a procedural piece is the same
    /// object with a different key.
    #[test]
    fn geometry_is_flat_on_the_wire() {
        let authored: Piece = serde_json::from_str(
            r#"{"id":"t","meshPath":"stage_lab/x.glb","kind":"truss",
                "pos":[0,0,3],"rot":[0,0,0],"scale":1}"#,
        )
        .expect("legacy piece still parses");
        assert!(matches!(&authored.geometry, Geometry::MeshPath(p) if p == "stage_lab/x.glb"));
        let json = serde_json::to_value(&authored).expect("piece serializes");
        assert_eq!(json["meshPath"], "stage_lab/x.glb");
        assert!(json.get("geometry").is_none());

        let generated: Piece = serde_json::from_str(
            r#"{"id":"t","procedural":{"truss":{"span":3.0}},"kind":"truss",
                "pos":[0,0,3],"rot":[0,0,0],"scale":1}"#,
        )
        .expect("procedural piece parses");
        assert!(matches!(
            generated.geometry,
            Geometry::Procedural(Procedural::Truss { span }) if (span - 3.0).abs() < 1e-6
        ));
        assert_eq!(
            serde_json::to_value(&generated).expect("piece serializes")["procedural"]["truss"]
                ["span"],
            3.0
        );
    }

    #[test]
    fn a_procedural_truss_is_framed_at_its_own_span() {
        let piece = |geometry| Piece {
            id: "t".into(),
            geometry,
            kind: "truss".into(),
            pos: [0.0, 0.0, 3.0],
            rot: [0.0; 3],
            scale: 1.0,
        };
        assert!((piece(Geometry::mesh("x.glb")).framing_half_extent() - 1.0).abs() < 1e-6);
        let generated = piece(Geometry::Procedural(Procedural::Truss { span: 12.3 }));
        assert!((generated.framing_half_extent() - 6.25).abs() < 1e-6);
    }

    #[test]
    fn authored_room_pieces_are_in_the_camera_frame() {
        let extent = scene().framing(&definitions()).bounds();
        assert!(extent.max.x >= 7.0, "{extent:?}");
        assert!(extent.min.y <= -7.0, "{extent:?}");
    }

    /// A 10x6 stage extends downstage of its overhead row.
    /// A fit of just the heads and cubic truss estimates cropped that edge
    /// while targeting empty space several metres above the actual hardware.
    #[test]
    fn front_frames_the_stage_foreground_below_a_horizontal_row() {
        let mut scene = scene();
        scene.fixtures.clear();
        scene.pieces.clear();
        for u in [-4.0, -2.0, 0.0, 2.0, 4.0] {
            for v in [-2.5, -1.5, -0.5, 0.5, 1.5, 2.5] {
                scene.pieces.push(Piece {
                    id: format!("deck-{u}-{v}"),
                    geometry: Geometry::mesh("stage_lab/stage_praticavel_2x1x1.glb"),
                    kind: "floor".into(),
                    pos: [u, v, 0.0],
                    rot: [0.0; 3],
                    scale: 1.0,
                });
            }
        }
        scene.pieces.push(Piece {
            id: "overhead".into(),
            geometry: Geometry::Procedural(Procedural::Truss { span: 10.0 }),
            kind: "truss".into(),
            pos: [0.0, -3.0, 5.17],
            rot: [0.0; 3],
            scale: 1.0,
        });
        let framing = scene.framing(&definitions());
        assert!(framing.bounds().max.z < 5.35, "{framing:?}");
        for aspect in [1.0, 16.0 / 9.0, 9.0 / 16.0] {
            let finder = luma_scene::Viewfinder::new(50.0, aspect);
            let camera =
                luma_scene::Camera::for_view(luma_scene::View::Front, &framing, None, &finder);
            for x in [-5.0, 5.0] {
                for y in [-3.0, 3.0] {
                    for z in [0.0, 1.01] {
                        let point = glam::Vec3::new(x, y, z);
                        let ndc = camera.project(point, aspect);
                        assert!(
                            ndc.x.abs() < 1.0 && ndc.y.abs() < 1.0 && (0.0..=1.0).contains(&ndc.z),
                            "stage corner {point:?} cropped at aspect {aspect}: {ndc:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn generated_truss_bounds_follow_length_rotation_and_scale() {
        let mut piece = Piece {
            id: "beam".into(),
            geometry: Geometry::Procedural(Procedural::Truss { span: 10.0 }),
            kind: "truss".into(),
            pos: [0.0, -3.0, 5.17],
            rot: [0.0; 3],
            scale: 1.0,
        };
        let horizontal = piece_box(&piece);
        assert!((horizontal.size().x - 10.0).abs() < 0.01, "{horizontal:?}");
        assert!((horizontal.max.z - 5.34).abs() < 0.01, "{horizontal:?}");
        assert!((horizontal.min.z - 5.0).abs() < 0.01, "{horizontal:?}");
        piece.rot[1] = std::f32::consts::FRAC_PI_2;
        piece.scale = 0.5;
        let vertical = piece_box(&piece);
        assert!((vertical.size().z - 5.0).abs() < 0.01, "{vertical:?}");
        assert!(
            vertical.size().x < 0.2 && vertical.size().y < 0.2,
            "{vertical:?}"
        );
    }

    #[test]
    fn a_node_draws_what_its_ref_names() {
        use luma_scene::catalog::pieces;
        use luma_scene::venue::Params;
        use Geometry as Drawn;
        let drawn = |stored: &str, params: &Params| {
            Geometry::of(AssetRef::parse(stored).unwrap(), params).unwrap()
        };
        let mut params = Params::default();
        params.set("span", 6.0);
        assert!(matches!(
            drawn("truss/straight", &params),
            Drawn::Procedural(Procedural::Truss { span }) if (span - 6.0).abs() < 1e-6
        ));
        assert!(matches!(
            drawn("stage_lab/speaker_dbr15.glb", &Params::default()),
            Drawn::MeshPath(path) if path == "stage_lab/speaker_dbr15.glb"
        ));
        let booth = pieces()
            .iter()
            .find(|p| matches!(p.geometry, luma_scene::catalog::Geometry::Assembly(_)))
            .expect("the catalog has an assembly");
        assert!(matches!(
            drawn(booth.id, &Params::default()),
            Drawn::Assembly(id) if id == booth.id
        ));
    }

    #[test]
    fn a_model_keeps_its_spelling_in_a_scene_file() {
        let hash = "a".repeat(64);
        let stored = format!("glb:{hash}");
        let asset = AssetRef::parse(&stored).unwrap();
        let model = Geometry::of(asset, &luma_scene::venue::Params::default()).unwrap();
        let written = serde_json::to_value(&model).unwrap();
        assert_eq!(written, serde_json::json!({ "model": { "hash": hash } }));
        let read: Geometry = serde_json::from_value(written).unwrap();
        assert_eq!(read, model);
        let placed = format!("{stored}@-1,0,0,0,2,0,0,0,1,0.5,0,3");
        let placed = Geometry::of(AssetRef::parse(&placed).unwrap(), &Default::default()).unwrap();
        let written = serde_json::to_value(&placed).unwrap();
        assert_eq!(serde_json::from_value::<Geometry>(written).unwrap(), placed);
        assert_ne!(placed, model);
        let prefixed = format!("glb:{hash}");
        for malformed in ["", "truss/straight", &prefixed] {
            let written = serde_json::json!({ "model": { "hash": malformed } });
            assert!(serde_json::from_value::<Geometry>(written).is_err());
        }
    }
}
