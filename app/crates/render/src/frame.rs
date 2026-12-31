use std::collections::HashMap;
use std::sync::Arc;

use glam::{Mat4, Vec2, Vec3};

use crate::assets::{HdrImage, Library};
use crate::overlay::Overlay;
use crate::panel::Panel;
use crate::scene_desc::{Geometry, Model, PrimitiveState, Scene};
use luma_scene::coords::{three_pose_from_data, three_to_world_basis, world_from_three};
use luma_scene::definition::{Beam, Definition, Drive};
use luma_scene::luminaire::{
    beam_direction, cone_from_opening, cone_of_beam, is_procedural, lens_for, luminaire_for,
    model_kind, output_lumens, pixel_lens, Lens, Luminaire, ModelKind, PIXEL_FIELD_DEG,
};
use luma_scene::mesh::{box_mesh, Glb, Image, Material, MeshData, Vertex};
use luma_scene::Aabb;

pub type Definitions = std::collections::BTreeMap<String, Definition>;

/// Shader cap shared by fixture surface lighting and volumetric transport.
pub const MAX_FIXTURE_CONES: usize = 512;

/// Indoor ground extent, beyond the artistic distance dissolve.
const FLOOR_EXTENT_M: f32 = 2000.0;

/// Say once per floor that its maps would not load. The frame falls back to
/// the plain ground, so this is the only trace of it.
fn warn_floor_once(floor: luma_scene::environment::Floor, error: &anyhow::Error) {
    static WARNED: std::sync::Mutex<Vec<luma_scene::environment::Floor>> =
        std::sync::Mutex::new(Vec::new());
    let mut warned = WARNED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !warned.contains(&floor) {
        warned.push(floor);
        log::warn!("floor {floor:?} is drawn plain: {error:#}");
    }
}

/// Where a one-lamp fixture's light leaves it and which way, in housing
/// space under `worlds`.
fn luminaire_face(built: &luma_fixture::Built, worlds: &[Mat4]) -> Option<(Vec3, Vec3)> {
    let (at, along) = luma_scene::library::beam(built, worlds, 0)?;
    Some((at, along.normalize_or_zero()))
}

pub(crate) const ROOM_PANEL: &str = "::room-panel:";

impl Frame {
    /// A panel faces in:
    /// the camera sees it from the side it faces, or not at all. One it sees
    /// nearly edge-on from outside the room fades ([`Self::shown`]): it is
    /// painted last, blended over the room, and kept out of the depth every
    /// other pass reads, as a hidden one is. Both still stop the sun
    /// ([`Self::looked_through`]).
    ///
    /// Run again whenever the camera is replaced after the frame was built.
    pub fn open_room_to_camera(&mut self) {
        let eye = self.camera.eye;
        let opaque = self.draws.len() - self.transparent.len();
        let tail = self.draws.split_off(opaque);
        let (mut fading, mut hidden) = (Vec::new(), Vec::new());
        for draw in std::mem::take(&mut self.draws) {
            if !self.meshes[draw.mesh].key.starts_with(ROOM_PANEL) {
                self.draws.push(draw);
            } else if (eye - draw.model.transform_point3(Vec3::ZERO))
                .dot(draw.model.transform_vector3(Vec3::Z))
                <= 0.0
            {
                hidden.push(draw);
            } else if self.shown(&draw) < 1.0 {
                fading.push(draw);
            } else {
                self.draws.push(draw);
            }
        }
        self.draws.extend(tail);
        self.transparent
            .extend(fading.iter().map(|_| Transparent::FadingWall));
        self.transparent
            .extend(hidden.iter().map(|_| Transparent::HiddenWall));
        self.draws.extend(fading.into_iter().chain(hidden));
    }

    /// Where in `draws` the room panels the camera looks through are, fading
    /// or hidden: walls to the light, and none to the camera.
    pub(crate) fn looked_through(&self) -> std::ops::Range<usize> {
        let walls = self
            .transparent
            .iter()
            .rev()
            .take_while(|kind| matches!(kind, Transparent::FadingWall | Transparent::HiddenWall))
            .count();
        self.draws.len() - walls..self.draws.len()
    }

    /// `draws` in an order that is theirs, not the camera's: glass and a room's
    /// panels stand in the frame by how they are seen.
    pub(crate) fn steady<'a>(&self, draws: impl Iterator<Item = &'a Draw>) -> Vec<&'a Draw> {
        let mut draws: Vec<&Draw> = draws.collect();
        draws.sort_by_cached_key(|draw| {
            (
                &self.meshes[draw.mesh].key,
                draw.model.to_cols_array().map(f32::to_bits),
            )
        });
        draws
    }

    /// How much of `draw` shows, from 0 to 1: all of it, unless it is a room
    /// panel a camera outside the room sees nearly edge-on. Such a panel
    /// fades as it turns, so it is gone by the time
    /// [`Self::open_room_to_camera`] takes it out, and the room reads as
    /// opened for the camera rather than drawn one-sided. From inside the
    /// room every panel is whole: the walls around a camera stay walls.
    pub(crate) fn shown(&self, draw: &Draw) -> f32 {
        /// The sine of the angle above a panel's plane, seen from its
        /// centre, at which it starts to fade.
        const EDGE_ON: f32 = 0.3;
        /// How far outside the room the camera is before panels fade at
        /// all, so stepping out through a wall does not change the others at
        /// once.
        const OUTSIDE_M: f32 = 1.0;
        let Some(room) = self.walls else {
            return 1.0;
        };
        if !self.meshes[draw.mesh].key.starts_with(ROOM_PANEL) {
            return 1.0;
        }
        let eye = self.camera.eye;
        let outside = (eye.clamp(room.min, room.max) - eye).length() / OUTSIDE_M;
        let facing = (eye - draw.model.transform_point3(Vec3::ZERO))
            .normalize_or_zero()
            .dot(draw.model.transform_vector3(Vec3::Z).normalize_or_zero());
        let turned = (facing / EDGE_ON).clamp(0.0, 1.0);
        1.0 - (1.0 - turned) * outside.min(1.0)
    }
}

const ROOM_FLOOR: &str = "::floor:room:";

/// The ground only receives: everything it could shade stands on it.
pub(crate) fn is_ground(mesh_key: &str) -> bool {
    matches!(mesh_key, "::floor" | "::outdoor-floor") || mesh_key.starts_with(ROOM_FLOOR)
}

/// A body stands at its light's mouth, so it casts no fixture
/// shadow and stops no haze, and the room's own maps leave it out.
pub(crate) fn is_luminaire(frame: &Frame, draw: &Draw) -> bool {
    matches!(draw.editor_object, Some(EditorObject::Fixture(_)))
        || crate::house::is_lamp(&frame.meshes[draw.mesh].key)
}

pub struct Draw {
    pub mesh: usize,
    /// Model-to-world transform.
    pub model: Mat4,
    /// Resolved material, after any per-fixture override.
    pub material: Material,
    pub textures: MaterialTextures,
    /// Several draws may share one object.
    pub editor_object: Option<EditorObject>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum EditorObject {
    /// One patched fixture, regardless of its number of mesh primitives.
    Fixture(String),
    /// One authored stage piece, regardless of its glTF node count.
    StagePiece(String),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct MaterialTextures {
    /// sRGB base-colour map.
    pub base_color: Option<usize>,
    /// Linear tangent-space normal map.
    pub normal: Option<usize>,
    /// Linear packed green-roughness/blue-metallic map.
    pub metallic_roughness: Option<usize>,
    /// Linear red-channel ambient-occlusion map.
    pub occlusion: Option<usize>,
    /// sRGB emissive map.
    pub emissive: Option<usize>,
}

/// One fixture's finite light cone, shared by opaque surface lighting and haze.
/// Field order mirrors the two `SoA` storage buffers the shaders bind: the
/// `position`/`range` pair alone drives the sphere reject.
///
/// The beam leaves a lens-sized disc at `position`, not a point. Its cone
/// converges on a virtual apex behind the lens ([`Self::apex`]); the angular
/// profile, the gobo, the shadow projection and the inverse-square falloff are
/// all measured from that apex, so the beam is exactly lens-wide at the lens,
/// the lit pool on a surface is the beam's own footprint, and a lens spreads
/// the same light rather than adding light. `range` and its taper are
/// measured from the lens, and nothing behind the lens plane is lit.
#[derive(Debug, Clone, Copy)]
pub struct FixtureCone {
    /// Centre of the lens, in world space: where the beam starts.
    ///
    /// On the front of the head, so it swings with pan/tilt at a fixed
    /// distance in front of the tilt pivot on the beam axis. The pivot is what
    /// stays still, and the offset runs along the ray, so a depth map seen
    /// from a fixed point stays valid under pan/tilt.
    pub position: Vec3,
    /// Cull radius from the lens, including the smoothly fading beam tail.
    pub range: f32,
    /// Unit beam axis.
    pub direction: Vec3,
    /// Cosine of the half-angle at which intensity falls to 50%.
    pub cos_beam: f32,
    /// Emitted colour, linear.
    pub color: Vec3,
    /// Dimmer times cone gain.
    pub intensity: f32,
    /// Cosine of the half-angle where the profile reaches zero.
    pub cos_field: f32,
    /// Bounded procedural gobo: 0 open, 1 radial spokes, 2 breakup grid.
    pub gobo: u32,
    /// Gobo rotation in radians around the beam axis.
    pub gobo_rotation: f32,
    /// Scattering multiplier for this cone in the participating medium.
    /// Stage fixtures and house lamps both use one; zero disables scattering.
    pub haze_gain: f32,
    /// The disc the beam leaves through, centred on `position`.
    pub lens: Lens,
}

impl FixtureCone {
    /// Distance from the virtual apex back to the lens plane, metres; zero for
    /// a point source. See [`Lens::apex_distance`].
    #[must_use]
    pub fn lens_distance(&self) -> f32 {
        self.lens.apex_distance(self.cos_field)
    }

    /// The cone's virtual apex: [`Self::lens_distance`] behind the lens centre
    /// on the beam axis. The projection centre of the angular profile, the gobo
    /// and the shadow map.
    ///
    /// It lies on the beam's own axis. A ray from it to any point of the beam
    /// crosses the lens plane inside the lens disc, so once the segment behind
    /// the lens plane is excluded, visibility from the apex is visibility from
    /// a point of the lens — exactly the lens centre on the axis.
    #[must_use]
    pub fn apex(&self) -> Vec3 {
        let direction = self.direction.try_normalize().unwrap_or(Vec3::NEG_Y);
        self.position - direction * self.lens_distance()
    }

    /// Reach from the virtual apex: `range + lens_distance`. The ball of this
    /// radius about [`Self::apex`] contains the lens ball of `range`, so a cone
    /// test against (apex, apex reach) is conservative for the beam.
    #[must_use]
    pub fn apex_reach(&self) -> f32 {
        self.range + self.lens_distance()
    }
}

#[derive(Debug, Clone, Copy)]
pub struct DirectionalLight {
    /// Unit world-space direction from the scene toward the light.
    pub direction: Vec3,
    /// Linear RGB colour multiplied by the configured intensity.
    pub radiance: Vec3,
    /// Directional shadow-camera anchor. Shading uses normalized `direction`;
    /// this exists only to keep the golden catalogue's captured projection exact.
    pub shadow_eye: Vec3,
    pub shadows: bool,
    /// Sanitized shadow-filter radius in shadow-map texels.
    pub shadow_softness: f32,
}

/// The key travels with the pixels because it is what makes an upload reusable:
/// successive frames of one rig name the same textures, and a renderer that can
/// recognise them uploads each mip chain once instead of once a frame. Without
/// it the only way to know two frames mean the same texture is to compare the
/// bytes.
#[derive(Clone)]
pub struct Texture {
    /// `"<asset>#img<n>"` — stable for as long as the asset is.
    pub key: String,
    pub image: Image,
}

#[derive(Clone)]
pub struct EnvironmentImage {
    /// Stable asset identity used by the renderer's resident cache.
    pub key: String,
    /// Decoded linear source pixels.
    pub image: HdrImage,
    pub intensity: f32,
    /// Rotation around world Z, in radians.
    pub rotation: f32,
    pub visible: bool,
}

/// Declared in paint order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transparent {
    /// A piece's see-through part ([`luma_scene::mesh::Glass`]), the farthest
    /// first: it tints what is behind it, and the light it lets past
    /// (`glass.rs`).
    Glass,
    Cables,
    /// A room panel the camera sees nearly edge-on from outside, fading
    /// ([`Frame::shown`]); in front of everything else in the room.
    FadingWall,
    /// A room panel between the camera and the room: not painted at all.
    HiddenWall,
}

#[derive(Clone, Copy, Debug)]
pub struct Hazer {
    /// Its nozzle, world space.
    pub position: Vec3,
    /// The way it throws, a unit vector.
    pub direction: Vec3,
}

pub struct Frame {
    pub meshes: Vec<MeshData>,
    pub images: Vec<Texture>,
    /// Opaque draws first, then one draw per entry of `transparent`, in that
    /// order. Depth-only passes take the opaque prefix; nothing in the tail
    /// writes depth.
    pub draws: Vec<Draw>,
    /// The pipeline each trailing transparent draw is painted with, in paint
    /// order. One list rather than a count per kind: a second count is a
    /// second definition of where the opaque prefix ends.
    pub transparent: Vec<Transparent>,
    /// Editor affordances, in paint order, after every lit draw.
    pub overlays: Vec<Overlay>,
    /// World point the transform gizmo in `overlays` stands on, if one is
    /// drawn. The picker takes its pivot from here rather than deriving one
    /// again — see `overlay::pivot`.
    pub gizmo_pivot: Option<Vec3>,
    /// Resolved fixture cones, capped at [`MAX_FIXTURE_CONES`].
    pub fixture_cones: Vec<FixtureCone>,
    /// The faces of cells among `fixture_cones`, each one light with its
    /// cells as its texture ([`crate::panel`]).
    pub panels: Vec<Panel>,
    /// Each laser projector's scan this frame (`crate::laser`). Drawn only
    /// through the camera's post chain, into the HDR scene.
    pub lasers: Vec<crate::laser::LaserScan>,
    /// The people in the venue (`crate::crowd`).
    pub crowd: Vec<luma_crowd::Person>,
    pub hazers: Vec<Hazer>,
    /// Supported fixture and house-light cones the venue can produce, capped
    /// at [`MAX_FIXTURE_CONES`] and independent of the current cue's output.
    /// The renderer uses this only to reserve shadow storage; dark emitters do
    /// not enter [`Self::fixture_cones`] or receive a prewarmed shadow map.
    pub fixture_shadow_capacity_hint: usize,
    pub fixture_surface_lighting: bool,
    pub fixture_shadows: bool,
    /// Retained shadow maps for every fixture, beyond the 16-map budget.
    pub geometry_shadows: bool,
    pub cluster_debug: bool,
    pub bounce: crate::scene_desc::BounceView,
    /// Linear, the `<color attach="background">` value.
    pub clear_color: Vec3,
    /// Linear ambient-light colour multiplied by its intensity.
    pub ambient: Vec3,
    /// The room [`Self::ambient`] and [`Self::directional`] belong to, when
    /// they are a house rig's stand-in for bounce rather than a whole sky.
    ///
    /// Both terms are uniform over the world, and the world here includes a
    /// ground plane that runs to the horizon. This is what stops a room's own
    /// light from lighting the horizon with it — see [`crate::house::Glow`].
    /// `None` leaves them unbounded, which is what an atmosphere, a thumbnail
    /// and a dark stage all want.
    pub room: Option<crate::house::Glow>,
    pub environment: Option<EnvironmentImage>,
    /// When [`Self::sky`] is set this **is** the sky's sun: same direction,
    /// same reddened colour, same scale. One source of truth for the disc in
    /// the picture, the colour of the horizon and the angle of every shadow.
    pub directional: Option<DirectionalLight>,
    /// Its presence also decides [`Self::directional`], [`Self::ambient`] and
    /// [`Self::environment`] — see `atmosphere::SkyFrame`.
    pub sky: Option<crate::atmosphere::SkyFrame>,
    /// Authored mean density; zero disables the pass.
    pub haze_density: f32,
    pub haze_appearance: luma_scene::environment::HazeAppearance,
    /// Physical support for indoor haze. Outdoors the density field is global.
    pub haze_bounds: luma_scene::Aabb,
    /// The room's walls, floor and ceiling, when it has them: the haze is
    /// held inside them, and none lies beyond.
    pub walls: Option<luma_scene::Aabb>,
    /// Equiangular samples per beam.
    pub haze_steps: u32,
    pub quality: crate::scene_desc::Quality,
    /// Fraction of the output resolution the haze pass runs at.
    ///
    /// The haze is a full-screen ray-march and is by far the most expensive
    /// thing in a lit frame, so halving it is a quarter of the work. The
    /// composite's depth-aware bilateral upsample exists for exactly this: the
    /// result is soft where the volume is soft and stays sharp across the
    /// silhouettes plain bilinear would smear. `1.0` is native; the goldens
    /// pin it there.
    pub haze_resolution: f32,
    /// The free-running clock, in seconds: the air's drift and the strobe
    /// flashes run on it, not on transport time, so both keep moving while
    /// playback is paused. A golden pins it.
    pub time: f32,
    /// Whether it shows what the ones before it did, for longer than a show
    /// holds a look between its flashes. The meter remembers a show
    /// over its flashes; a picture that holds still is metered as it is, or
    /// a bright one before it would keep it dark for a minute.
    pub still: bool,
    /// Diagnostic output. `Pbr` is the display path.
    pub debug_view: crate::scene_desc::DebugView,
    pub look: crate::scene_desc::Look,
    pub camera: Camera,
    /// The ground's floor material, when the subject is a venue and its
    /// maps loaded. The ground draw then carries the maps in its material
    /// slots and is shaded by `floor.wgsl`; without it the ground is one
    /// flat colour.
    pub floor: Option<crate::floor::Surface>,
}

/// A look-at camera. The orbit parameterisation belongs in `luma-scene`; this is only what the projection needs.
#[derive(Debug, Clone, Copy)]
pub struct Camera {
    /// Eye position, world space.
    pub eye: Vec3,
    /// Look-at point, world space.
    pub target: Vec3,
    /// Vertical field of view in degrees.
    pub fov_y_deg: f32,
}

/// Deduplicating upload bank: one copy per (asset, primitive) and per (asset,
/// image), however many fixtures reference it.
#[derive(Default)]
pub(crate) struct Bank {
    meshes: Vec<MeshData>,
    images: Vec<Texture>,
    mesh_keys: HashMap<String, usize>,
    image_keys: HashMap<String, usize>,
}

impl Bank {
    pub(crate) fn meshes(&self) -> &[MeshData] {
        &self.meshes
    }

    pub(crate) fn insert(&mut self, key: String, build: impl FnOnce() -> MeshData) -> usize {
        let identity = key.clone();
        intern(&mut self.meshes, &mut self.mesh_keys, key, || {
            let mut mesh = build();
            mesh.key = identity;
            mesh
        })
    }

    /// [`Self::insert`] for a mesh that carries its key.
    pub(crate) fn share(&mut self, mesh: &MeshData) -> usize {
        if let Some(&i) = self.mesh_keys.get(mesh.key.as_str()) {
            return i;
        }
        self.mesh_keys.insert(mesh.key.clone(), self.meshes.len());
        self.meshes.push(mesh.clone());
        self.meshes.len() - 1
    }

    fn insert_image(&mut self, key: String, build: impl FnOnce() -> Image) -> usize {
        let identity = key.clone();
        intern(&mut self.images, &mut self.image_keys, key, || Texture {
            key: identity,
            image: build(),
        })
    }
}

/// Authored art expands to one draw per glTF primitive, each at its node's
/// world transform; a generated family is a single mesh at `root` wearing
/// [`crate::materials::ALUMINIUM`]. The one place that knows how a [`Geometry`]
/// becomes drawable: the lit pass builds placed pieces through here, and
/// `overlay::build` builds the builder's ghost through here, so a piece and its
/// preview can never be different shapes.
pub(crate) fn piece_draws(
    geometry: &Geometry,
    root: Mat4,
    lib: &mut Library,
    bank: &mut Bank,
    editor_object: Option<EditorObject>,
) -> anyhow::Result<Vec<Draw>> {
    Ok(match geometry {
        Geometry::MeshPath(path) => glb_draws(bank, path, lib.get(path)?, root, editor_object),
        Geometry::Procedural(procedural) => {
            let key = procedural.mesh_key();
            // Baked once per process, not once per frame: the bank is rebuilt
            // every frame and the lattice is the most expensive geometry in
            // the venue to generate.
            let mesh = bank.insert(key.clone(), || lib.procedural(&key, || procedural.mesh()));
            vec![Draw {
                mesh,
                model: root,
                material: crate::materials::ALUMINIUM,
                textures: MaterialTextures::default(),
                editor_object,
            }]
        }
        Geometry::MissingFixture {} => glb_draws(
            bank,
            "missing-fixture",
            &crate::scene_desc::MISSING_FIXTURE,
            root,
            editor_object,
        ),
        Geometry::Model(model) => model.glb.as_ref().map_or_else(Vec::new, |glb| {
            let asset = format!("model:{}", model.file);
            let root = root * model.placement.matrix();
            glb_draws(bank, &asset, glb, root, editor_object)
        }),
        // Each part is the mesh case again, at the layout's transform. Every
        // draw carries the same `editor_object`, which is the whole of what
        // makes a booth one thing to click, select and drag.
        Geometry::Assembly(_) => {
            let mut draws = Vec::new();
            for placement in luma_scene::catalog::assembly_placements(geometry.parts(), lib)? {
                draws.extend(piece_draws(
                    &Geometry::MeshPath(placement.mesh.to_string()),
                    root * placement.transform,
                    lib,
                    bank,
                    editor_object.clone(),
                )?);
            }
            draws
        }
    })
}

/// A whole file at `root`, its node hierarchy applied. `asset` is what its
/// meshes and images are keyed by.
fn glb_draws(
    bank: &mut Bank,
    asset: &str,
    glb: &Glb,
    root: Mat4,
    editor_object: Option<EditorObject>,
) -> Vec<Draw> {
    let worlds = glb.world_matrices(root, &HashMap::new());
    let mirrored = root.determinant() < 0.0;
    glb.nodes
        .iter()
        .zip(&worlds)
        .flat_map(|(node, world)| node.primitives.iter().map(move |&p| (p, *world)))
        .map(|(p, world)| glb_draw(bank, asset, glb, p, mirrored, world, editor_object.clone()))
        .collect()
}

/// One implementation shared by the frame
/// builder's fixture pass and the overlay's placement ghost, so a held light
/// previews exactly the body its commit will draw — the ghost used to stand a
/// scaled truss corner in for every fixture, which said "something is held"
/// and lied about what.
///
/// A procedural bar is its dimension box, turned the quarter onto the mount
/// normal the frame builder documents; a modelled kind is its bundled mesh at
/// the definition's physical dimensions; a definition that is neither — a
/// laser projector — draws its dimension box too.
pub(crate) fn housing_draws(
    def: &Definition,
    fixture_path: &str,
    base: Mat4,
    pan_tilt: [f32; 2],
    lib: &mut Library,
    bank: &mut Bank,
    editor_object: Option<EditorObject>,
) -> anyhow::Result<Vec<Draw>> {
    // A library fixture is its own build, emitters dark.
    if let Some(built) = &def.built {
        let worlds = luma_scene::library::worlds(built, &[]);
        let mut draws = crate::library_housing::draws(
            built,
            fixture_path,
            base,
            &worlds,
            lib,
            bank,
            editor_object.as_ref(),
            |_, _| {},
        );
        if let Some(imported) = &def.imported {
            draws.extend(crate::library_housing::model_draws(
                imported,
                base,
                &worlds,
                bank,
                editor_object.as_ref(),
            ));
        }
        return Ok(draws);
    }
    match def.drive() {
        Drive::Laser => {
            return Ok(crate::laser_housing::draws(
                def,
                base,
                bank,
                editor_object.as_ref(),
            ));
        }
        Drive::Hue => {
            return Ok(crate::hue_housing::draws(
                def,
                base,
                bank,
                editor_object.as_ref(),
                Vec3::ZERO,
            ));
        }
        Drive::Dmx | Drive::Haze => {}
    }
    // A bar, and anything the mesh table has no answer for. Drawing the stated
    // box is not a guess — the dimensions are the definition's own — and it is
    // the only alternative to a fixture with arrows, a cone and no body, which
    // is what an unrecognised `Type` used to get.
    let Some(kind) = model_kind(def).filter(|_| !is_procedural(def)) else {
        let dims = def.dimensions_m();
        let body = bank.insert(format!("::housing-box:{fixture_path}"), || {
            box_mesh(Vec3::from(dims))
        });
        return Ok(vec![Draw {
            mesh: body,
            textures: MaterialTextures::default(),
            // The quarter turn puts the box's *depth* along the mount axis, so
            // its front face lands on the mount normal — the beam — and its
            // back face `depth / 2` above the origin, which is where
            // `catalog::clamp_standoff` puts the clamp.
            model: base * Mat4::from_rotation_x(std::f32::consts::FRAC_PI_2),
            material: crate::materials::POWDER_COAT,
            editor_object,
        }]);
    };
    let mesh_rel = format!("bodies/{}", kind.mesh());
    let glb = lib.get(&mesh_rel)?;
    let worlds = housing_worlds(glb, def, kind, base, pan_tilt);
    let mut draws = Vec::new();
    for (node, world) in glb.nodes.iter().zip(&worlds) {
        for &p in &node.primitives {
            // The library has already dressed the body in powder coat
            // (`materials`), so the room and the ghost draw the same finish.
            draws.push(glb_draw(
                bank,
                &mesh_rel,
                glb,
                p,
                false,
                *world,
                editor_object.clone(),
            ));
        }
    }
    Ok(draws)
}

/// World matrices of a bundled housing mesh at `base`, scaled per axis to the
/// definition's physical dimensions (measured on the unscaled mesh) and, for a
/// moving head, articulated.
///
/// A moving head's `arm` pans about its own vertical and its `head` tilts
/// about the arm's horizontal, by the same `[pan, tilt]` degrees
/// [`beam_direction`] turns into the beam axis, so the drawn head points along
/// its beam. Each rotation is conjugated by the dimension scale
/// (`S⁻¹ · R · S` on the node's local transform): the pivots land where the
/// scaled mesh puts them and the head turns rigidly instead of shearing.
fn housing_worlds(
    glb: &Glb,
    def: &Definition,
    kind: ModelKind,
    base: Mat4,
    [pan, tilt]: [f32; 2],
) -> Vec<Mat4> {
    let extents = {
        let (lo, hi) = glb.bounds();
        hi - lo
    };
    let desired = Vec3::from(def.dimensions_m());
    let axis = |d: f32, e: f32| if e > 0.0 { d / e } else { 1.0 };
    let scale = Mat4::from_scale(Vec3::new(
        axis(desired.x, extents.x),
        axis(desired.y, extents.y),
        axis(desired.z, extents.z),
    ));
    let mut overrides = HashMap::new();
    if kind == ModelKind::MovingHead {
        if let (Some(arm), Some(head)) = (glb.node_index("arm"), glb.node_index("head")) {
            let unscale = scale.inverse();
            // Three space is data space with Y and Z swapped, a reflection:
            // data `Rz(-pan)` is three `Ry(+pan)`, data `Rx(+tilt)` is three
            // `Rx(-tilt)` (see the backend `fixture-kinematics` crate's module note).
            let turns = [
                (arm, Mat4::from_rotation_y(pan.to_radians())),
                (head, Mat4::from_rotation_x(-tilt.to_radians())),
            ];
            for (node, turn) in turns {
                overrides.insert(node, glb.nodes[node].local * unscale * turn * scale);
            }
        }
    }
    glb.world_matrices(base * scale, &overrides)
}

/// On a mesh with a `head` node the lens sits on the head's front face, on the
/// beam axis through the head's pivot, so it turns with the head and never
/// moves relative to it. A spec-sheet `Physical.Lens@OffsetM` (pivot to lens
/// along the beam) wins over the mesh's face. A mesh with no head uses its
/// bottom face below the origin, the mount normal side.
fn lens_centre(glb: &Glb, worlds: &[Mat4], def: &Definition, base: Mat4, direction: Vec3) -> Vec3 {
    let measured = def
        .physical
        .as_ref()
        .and_then(|p| p.lens.as_ref())
        .and_then(|l| l.offset_m)
        .filter(|d| d.is_finite() && *d >= 0.0);
    let Some(head) = glb.node_index("head") else {
        let origin = base.transform_point3(Vec3::ZERO);
        return measured.map_or_else(
            || worlds[0].transform_point3(Vec3::new(0.0, glb.bounds().0.y, 0.0)),
            |offset| origin + direction * offset,
        );
    };
    let pivot = worlds[head].transform_point3(Vec3::ZERO);
    if let Some(offset) = measured {
        return pivot + direction * offset;
    }
    glb.node_bounds(head).map_or(pivot, |(lo, hi)| {
        // Rest emission is three `-Y`: the front face is the head's lowest.
        let centre = (lo + hi) * 0.5;
        worlds[head].transform_point3(Vec3::new(centre.x, lo.y, centre.z))
    })
}

pub(crate) fn glb_draw(
    bank: &mut Bank,
    asset: &str,
    glb: &Glb,
    p: usize,
    mirrored: bool,
    model: Mat4,
    editor_object: Option<EditorObject>,
) -> Draw {
    let prim = &glb.primitives[p];
    let side = if mirrored { "#mirrored" } else { "" };
    let mesh = bank.insert(format!("{asset}#{p}{side}"), || MeshData {
        key: String::new(),
        vertices: Arc::clone(&prim.vertices),
        indices: glb.indices(p, mirrored),
    });
    let mut image = |i: usize| {
        bank.insert_image(format!("{asset}#img{i}"), || Image {
            width: glb.images[i].width,
            height: glb.images[i].height,
            rgba: glb.images[i].rgba.clone(),
        })
    };
    let textures = MaterialTextures {
        base_color: prim.base_color_image.map(&mut image),
        normal: prim.normal_image.map(&mut image),
        metallic_roughness: prim.metallic_roughness_image.map(&mut image),
        occlusion: prim.occlusion_image.map(&mut image),
        emissive: prim.emissive_image.map(&mut image),
    };
    Draw {
        mesh,
        model,
        material: prim.material,
        textures,
        editor_object,
    }
}

/// The middle of a draw's box, world space.
fn draw_middle(draw: &Draw, meshes: &[MeshData]) -> Vec3 {
    let (mut lo, mut hi) = (Vec3::INFINITY, Vec3::NEG_INFINITY);
    for vertex in meshes[draw.mesh].vertices.iter() {
        lo = lo.min(Vec3::from(vertex.position));
        hi = hi.max(Vec3::from(vertex.position));
    }
    draw.model.transform_point3((lo + hi) * 0.5)
}

fn intern<T>(
    store: &mut Vec<T>,
    keys: &mut HashMap<String, usize>,
    key: String,
    build: impl FnOnce() -> T,
) -> usize {
    if let Some(&i) = keys.get(&key) {
        return i;
    }
    let i = store.len();
    store.push(build());
    keys.insert(key, i);
    i
}

/// Pixel centres of a procedural bar/matrix, in fixture-local three space.
fn pixel_positions(def: &Definition, head_count: usize) -> Vec<Vec3> {
    let phys = def.physical.as_ref();
    // 200 mm here vs `extractPhysicalDimensions`'s 300 mm: two defaults for one
    // concept, ported as-is because the goldens pin real dimensions anyway.
    let dim = |get: fn(&luma_scene::definition::Dimensions) -> f32| {
        phys.and_then(|p| p.dimensions.as_ref())
            .map_or(0.2, |d| get(d).max(1.0) / 1000.0)
    };
    let (width, height, depth) = (dim(|d| d.width), dim(|d| d.height), dim(|d| d.depth));

    let layout = phys.and_then(|p| p.layout.as_ref());
    let (mut lw, mut lh) = layout.map_or((1, 1), |l| (l.width.max(1), l.height.max(1)));
    if lw == 1 && lh == 1 && head_count > 1 {
        lw = head_count as u32;
        lh = 1;
    }
    let (hw, hh) = (width / lw as f32, height / lh as f32);
    let (start_x, start_y) = (-width / 2.0 + hw / 2.0, height / 2.0 - hh / 2.0);
    let mut out = Vec::new();
    for y in 0..lh {
        for x in 0..lw {
            out.push(Vec3::new(
                start_x + x as f32 * hw,
                start_y - y as f32 * hh,
                depth / 2.0 + 0.001,
            ));
        }
    }
    out
}

/// Not one quad. The outdoor ground is 400 km wide, and the rasteriser's
/// interpolation over a triangle that size, clipped at the near plane, put
/// a ground pixel's world position up to a metre from where it is, and a
/// different metre for every camera. Every shadow, light pool and fog
/// lookup on the ground read that position, so the stage's shadows jumped
/// about as the camera orbited. Small cells near the stage keep the error
/// to their own, small, size.
pub(crate) fn ground_mesh(extent: f32) -> MeshData {
    let half = extent / 2.0;
    let mut steps = vec![0.0_f32];
    let mut step = 0.5_f32;
    while step < half {
        steps.push(step);
        step *= 2.0;
    }
    steps.push(half);
    let lines: Vec<f32> = steps
        .iter()
        .rev()
        .map(|s| -s)
        .chain(steps.iter().skip(1).copied())
        .collect();
    let n = lines.len() as u32;
    let vertices: Vec<Vertex> = lines
        .iter()
        .flat_map(|&y| {
            lines.iter().map(move |&x| Vertex {
                position: [x, y, 0.0],
                normal: [0.0, 0.0, 1.0],
                uv: [0.0, 0.0],
                tangent: [1.0, 0.0, 0.0, 1.0],
            })
        })
        .collect();
    let mut indices = Vec::new();
    for j in 0..n - 1 {
        for i in 0..n - 1 {
            let a = j * n + i;
            let (b, c, d) = (a + 1, a + n + 1, a + n);
            indices.extend([a, b, c, a, c, d]);
        }
    }
    MeshData {
        key: String::new(),
        vertices: vertices.into(),
        indices: indices.into(),
    }
}

/// An XY panel centred on the origin, normal +Z, cut into cells of a metre
/// or less: a wall is lit per point like the floor, and one triangle the
/// size of a wall would be lit from a handful of them.
pub(crate) fn panel_mesh(width: f32, height: f32) -> MeshData {
    let (nx, ny) = (width.ceil().max(1.0) as u32, height.ceil().max(1.0) as u32);
    let vertices: Vec<Vertex> = (0..=ny)
        .flat_map(|j| {
            (0..=nx).map(move |i| {
                let (u, v) = (i as f32 / nx as f32, j as f32 / ny as f32);
                Vertex {
                    position: [(u - 0.5) * width, (v - 0.5) * height, 0.0],
                    normal: [0.0, 0.0, 1.0],
                    uv: [u, v],
                    tangent: [1.0, 0.0, 0.0, 1.0],
                }
            })
        })
        .collect();
    let mut indices = Vec::new();
    for j in 0..ny {
        for i in 0..nx {
            let a = j * (nx + 1) + i;
            let (b, c, d) = (a + 1, a + nx + 2, a + nx + 1);
            indices.extend([a, b, c, a, c, d]);
        }
    }
    MeshData {
        key: String::new(),
        vertices: vertices.into(),
        indices: indices.into(),
    }
}

/// XY quad centred on the origin, normal +Z — a three `PlaneGeometry` before
/// any rotation.
pub(crate) fn plane_mesh(width: f32, height: f32) -> MeshData {
    let (w, h) = (width / 2.0, height / 2.0);
    let corners = [(-w, -h), (w, -h), (w, h), (-w, h)];
    MeshData {
        key: String::new(),
        vertices: corners
            .iter()
            .map(|&(x, y)| Vertex {
                position: [x, y, 0.0],
                normal: [0.0, 0.0, 1.0],
                uv: [0.0, 0.0],
                tangent: [1.0, 0.0, 0.0, 1.0],
            })
            .collect::<Vec<_>>()
            .into(),
        indices: vec![0, 1, 2, 0, 2, 3].into(),
    }
}

/// A [`Scene`] carries a pinned `state` map because that is what a golden is:
/// a frame with its inputs frozen. A live viewport has no such map — it has an
/// evaluator that answers the same question per frame. Threading the lookup
/// through [`build_with`] is what lets both callers share one assembly path
/// instead of the live one growing a second, drifting copy of it.
pub type StateSource<'a> = &'a dyn Fn(&str, usize) -> Option<PrimitiveState>;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Moment {
    /// The instant, on the free-running clock: the heads' state, the air's
    /// drift and the camera shake are this instant's. Becomes [`Frame::time`].
    pub time: f64,
    /// The frame's share of the free-running clock: a strobe shows the
    /// fraction of it during which its gate is on.
    pub slice: luma_scene::strobe::Slice,
    /// The playing track's low-band envelope at `time`, 0..=1, for the bass
    /// shake. Zero without a track.
    pub bass: f32,
}

impl Moment {
    #[must_use]
    pub fn at(time: f64) -> Self {
        let length = crate::footage::FRAME_S;
        Self {
            time,
            slice: luma_scene::strobe::Slice {
                open: time - length,
                length,
            },
            bass: 0.0,
        }
    }
}

pub fn build(
    scene: &Scene,
    definitions: &Definitions,
    time: f32,
    lib: &mut Library,
) -> anyhow::Result<Frame> {
    build_with(
        scene,
        definitions,
        &|id, head| scene.primitive(id, head),
        time,
        lib,
    )
}

/// Everything else about the scene — rig geometry, camera, render dials — is
/// still the scene's. This is the only per-frame-varying input a live viewport
/// has, which is why it is the only one lifted out.
pub fn build_with(
    scene: &Scene,
    definitions: &Definitions,
    state: StateSource<'_>,
    time: f32,
    lib: &mut Library,
) -> anyhow::Result<Frame> {
    build_at(scene, definitions, state, Moment::at(f64::from(time)), lib)
}

/// [`build_with`] at a [`Moment`]: a frame whose display interval is not
/// [`crate::footage::FRAME_S`], or whose camera the footage look shakes.
pub fn build_at(
    scene: &Scene,
    definitions: &Definitions,
    state: StateSource<'_>,
    moment: Moment,
    lib: &mut Library,
) -> anyhow::Result<Frame> {
    profiling::scope!("build_at");
    let time = moment.time as f32;
    let min_light = crate::quality::QualityBudget::of(scene.render.quality).min_light_intensity;
    let exposed = |head_state: PrimitiveState| {
        head_state.dimmer * luma_scene::strobe::gain(head_state.strobe, moment.slice)
    };
    let r = three_to_world_basis();
    let mut bank = Bank::default();
    let mut draws = Vec::new();
    let mut fixture_cones = Vec::new();
    let mut hazers = Vec::new();
    let mut panels = Vec::new();
    let mut fixture_shadow_capacity_hint: usize = 0;

    // A room with a size is a box around a floor centred on the origin. Each
    // panel faces in, and the pipeline culls back faces, so a camera outside
    // the room looks in through the wall nearest it.
    if let Some([width, depth, height]) = scene.render.walls() {
        use std::f32::consts::{FRAC_PI_2, PI};
        let panels = [
            (
                width,
                height,
                Vec3::new(0.0, height / 2.0, depth / 2.0),
                Mat4::from_rotation_y(PI),
            ),
            (
                width,
                height,
                Vec3::new(0.0, height / 2.0, -depth / 2.0),
                Mat4::IDENTITY,
            ),
            (
                depth,
                height,
                Vec3::new(-width / 2.0, height / 2.0, 0.0),
                Mat4::from_rotation_y(FRAC_PI_2),
            ),
            (
                depth,
                height,
                Vec3::new(width / 2.0, height / 2.0, 0.0),
                Mat4::from_rotation_y(-FRAC_PI_2),
            ),
            (
                width,
                depth,
                Vec3::new(0.0, height, 0.0),
                Mat4::from_rotation_x(FRAC_PI_2),
            ),
        ];
        for (along, across, at, turn) in panels {
            let mesh = bank.insert(format!("{ROOM_PANEL}{along}x{across}"), || {
                panel_mesh(along, across)
            });
            draws.push(Draw {
                mesh,
                textures: MaterialTextures::default(),
                model: Mat4::from_mat3(r) * Mat4::from_translation(at) * turn,
                material: Material {
                    base_color: Vec3::splat(scene.render.wall_shade),
                    ..crate::materials::VENUE_WALL
                },
                editor_object: None,
            });
        }
    }

    // An atmosphere answers three questions a scene would otherwise answer
    // separately — what is behind the geometry, what fills the shadows, and
    // where the key light comes from. Resolving it here, before anything is
    // built, is what stops those three drifting apart, and it is also what the
    // ground quad below needs: outdoors the floor and the sky's ground are the
    // same ground.
    let sky = scene.render.sky.as_ref().map(crate::atmosphere::resolve);

    // Model space stays three-space throughout: every model matrix below is
    // `to_world · (a three-space pose)`, so mesh data and local offsets
    // need no per-vertex conversion.
    //
    // Outdoors the atmosphere attenuates geometry over kilometres, so the
    // floor must reach the outdoor clipping distance. Indoors its rim stays
    // beyond the artistic horizon dissolve. Neither extent measures the venue.
    let to_world = Mat4::from_mat3(r);
    // A walled room's floor ends at its walls: past them is outside the
    // building, and a floor there would take the room's light through them.
    let floor = match scene.render.walls() {
        Some([width, depth, _]) if sky.is_none() => bank
            .insert(format!("{ROOM_FLOOR}{width}x{depth}"), || {
                panel_mesh(width, depth)
            }),
        _ => {
            let (floor_key, floor_extent) = if sky.is_some() {
                ("::outdoor-floor", crate::atmosphere::MAX_DISTANCE_M * 4.0)
            } else {
                ("::floor", FLOOR_EXTENT_M)
            };
            bank.insert(floor_key.into(), || ground_mesh(floor_extent))
        }
    };
    // A venue's floor material. Its maps are 2K images, so they go through
    // the library's cache, and a set that will not load leaves the plain
    // ground rather than no picture.
    let quality = scene.render.quality;
    let floor_surface = scene
        .render
        .house
        .filter(|_| scene.render.show_floor)
        .map(|house| crate::floor::Surface::of(house.floor(), quality));
    let floor_maps = floor_surface.and_then(|surface| {
        crate::floor::maps(lib, &surface, quality)
            .inspect_err(|error| warn_floor_once(surface.floor, error))
            .ok()
    });
    let floor_surface = floor_surface.filter(|_| floor_maps.is_some());
    let floor_textures = floor_maps.map_or_else(MaterialTextures::default, |(own, transition)| {
        let name = floor_surface.map_or("", |s| s.floor.set());
        let size = own.albedo.width;
        let mut image = |role: &str, set: &str, map: Image| {
            bank.insert_image(format!("::floor:{set}:{size}:{role}"), || map)
        };
        let transition_name = floor_surface.and_then(|s| s.transition()).unwrap_or("");
        MaterialTextures {
            base_color: Some(image("albedo", name, own.albedo)),
            normal: Some(image("detail", name, own.detail)),
            metallic_roughness: None,
            occlusion: transition
                .as_ref()
                .map(|maps| image("detail", transition_name, maps.detail.clone())),
            emissive: transition.map(|maps| image("albedo", transition_name, maps.albedo)),
        }
    });
    if scene.render.show_floor {
        draws.push(Draw {
            mesh: floor,
            textures: floor_textures,
            model: to_world * Mat4::from_rotation_x(-std::f32::consts::FRAC_PI_2),
            // Indoors this is the venue's black floor. Outdoors it is the
            // ground, and the ground already has an albedo: the one the sky
            // bounces sunlight off. Spelling it twice would let a venue's
            // near floor and the same ground at the horizon disagree, which
            // is visible as a seam exactly where the distance fade dissolves
            // one into the other.
            material: sky.map_or(crate::materials::VENUE_FLOOR, |sky| Material {
                base_color: sky.ground_albedo,
                ..crate::materials::GROUND
            }),
            editor_object: None,
        });
    }

    // Haze is an authored environment, not a simulation of hazer fixtures.
    let haze_density = scene.render.haze.density;

    for fixture in &scene.fixtures {
        let Some(def) = definitions.get(&fixture.fixture_path) else {
            continue;
        };
        let base = to_world * three_pose_from_data(fixture.pos, fixture.rot);

        if let Some(built) = &def.built {
            // Each cell is asked for once: a fixture reads one again for its
            // pan, its beam, its face and each of its emitters.
            let states: Vec<PrimitiveState> = (0..built.cells.len().max(1))
                .map(|cell| state(&fixture.id, cell).unwrap_or(DARK))
                .collect();
            let cell_state = |cell: usize| states[cell.min(states.len() - 1)];
            // Each head turns by its own pan and tilt, which its lowest
            // cell's primitive carries.
            let heads: Vec<[f32; 2]> = (0..built.head_count())
                .map(|head| {
                    built
                        .head_cell(head)
                        .map_or([0.0; 2], |cell| cell_state(cell).position)
                })
                .collect();
            let (back, worlds) = luma_scene::library::aimed(built, &heads, fixture.aim);
            let base = base * back;
            draws.extend(crate::library_housing::draws(
                built,
                &fixture.fixture_path,
                base,
                &worlds,
                lib,
                &mut bank,
                Some(&EditorObject::Fixture(fixture.id.clone())),
                |cell, material| {
                    let s = cell_state(cell as usize);
                    material.emissive = Vec3::from(s.color) * exposed(s) * 5.0;
                },
            ));
            if let Some(imported) = &def.imported {
                draws.extend(crate::library_housing::model_draws(
                    imported,
                    base,
                    &worlds,
                    &mut bank,
                    Some(&EditorObject::Fixture(fixture.id.clone())),
                ));
            }
            // Every cone shares the fixture's own output and beam angle, the
            // library's measurement of the whole fixture: a cell of a strobe
            // is a sixteenth of a strobe, not one pixel of a bar. Only an
            // imported fixture of unlike beams has optics for each.
            let whole = luminaire_for(def, model_kind(def));
            let luminaire = cone_from_opening(whole);
            let mixed = def.imported.as_ref().map_or(&[][..], |i| i.mixed_beams());
            let mut beams: Vec<(Vec3, Vec3, Lens, usize, Option<&Beam>)> = Vec::new();
            if built.cells.len() <= built.heads.len() {
                for (i, head) in built.heads.iter().enumerate() {
                    let Some((at, dir)) = luma_scene::library::beam(built, &worlds, i) else {
                        continue;
                    };
                    let cell = built
                        .cells
                        .iter()
                        .position(|c| c.node == Some(head.node))
                        .unwrap_or(i);
                    let lens = Lens {
                        radius: head.size[0].max(head.size[1]) / 2.0,
                    };
                    beams.push((at, dir, lens, cell, mixed.get(i)));
                }
            }
            fixture_shadow_capacity_hint = fixture_shadow_capacity_hint
                .saturating_add(beams.len())
                .min(MAX_FIXTURE_CONES);
            let lensed = !beams.is_empty();
            // Each cell carries its share of the fixture's lumens, lit or
            // not: the cells together are the fixture, no more.
            let count = beams.len().max(1) as f32;
            for (at, dir, lens, cell, own) in beams {
                if fixture_cones.len() >= MAX_FIXTURE_CONES {
                    break;
                }
                let state = cell_state(cell);
                let intensity = exposed(state);
                if intensity <= min_light {
                    continue;
                }
                let (cone, count) = own.map_or((luminaire, count), |beam| {
                    (cone_of_beam(beam, whole.lumens / count), 1.0)
                });
                fixture_cones.push(FixtureCone {
                    position: base.transform_point3(at),
                    range: cone.range,
                    direction: base.transform_vector3(dir).normalize_or_zero(),
                    cos_beam: cone.cos_beam,
                    color: Vec3::from(state.color),
                    intensity: intensity * cone.gain / count,
                    cos_field: cone.cos_field,
                    gobo: state.gobo.min(2),
                    gobo_rotation: state.gobo_rotation,
                    haze_gain: 1.0,
                    lens,
                });
            }
            if lensed {
                continue;
            }
            // A face of many cells (an LED panel, a bar, a strobe) is one
            // light: the rectangle of the face, with its cells as its
            // texture ([`crate::panel`]). Its cone is the lit cells' bounds:
            // it leaves the middle of them, through an opening that holds
            // them all.
            let faces = luma_scene::library::faces(built);
            let footprint = lib.footprint(luminaire.cos_beam, luminaire.cos_field);
            let count = faces
                .iter()
                .map(|face| face.cells.len())
                .sum::<usize>()
                .max(1) as f32;
            fixture_shadow_capacity_hint = fixture_shadow_capacity_hint
                .saturating_add(faces.len())
                .min(MAX_FIXTURE_CONES);
            for face in faces {
                if fixture_cones.len() >= MAX_FIXTURE_CONES {
                    break;
                }
                // A cell driven black is as dark as one dimmed out.
                let mut whole = (Vec2::INFINITY, Vec2::NEG_INFINITY);
                let mut lit = whole;
                let mut finest = f32::INFINITY;
                let mut cells = Vec::new();
                let mut head_state = None;
                for &cell in &face.cells {
                    let at = Vec2::from(face.across(built.cells[cell].centre));
                    let size = Vec2::from(built.cells[cell].size);
                    whole = (whole.0.min(at - size / 2.0), whole.1.max(at + size / 2.0));
                    finest = finest.min(size.min_element());
                    let state = cell_state(cell);
                    let colour = Vec3::from(state.color);
                    let intensity = exposed(state);
                    if intensity * colour.max_element() <= min_light {
                        continue;
                    }
                    lit = (lit.0.min(at - size / 2.0), lit.1.max(at + size / 2.0));
                    head_state.get_or_insert(state);
                    cells.push(crate::panel::Cell {
                        at,
                        size,
                        colour,
                        intensity,
                    });
                }
                let Some(head_state) = head_state else {
                    continue;
                };
                let intensity: f32 = cells.iter().map(|cell| cell.intensity).sum();
                let color = cells
                    .iter()
                    .map(|cell| cell.colour * cell.intensity)
                    .sum::<Vec3>()
                    / intensity;
                let world = base * worlds[face.node];
                let direction = world.transform_vector3(face.normal).normalize_or_zero();
                let right = world.transform_vector3(face.right);
                // Square to the beam, whatever a skewed pose did.
                let right = (right - direction * right.dot(direction)).normalize_or_zero();
                let middle = (lit.0 + lit.1) / 2.0;
                let position = world.transform_point3(
                    face.right * middle.x
                        + face.normal.cross(face.right) * middle.y
                        + face.normal * built.cells[face.cells[0]].centre.dot(face.normal),
                );
                for cell in &mut cells {
                    cell.at -= middle;
                }
                panels.push(Panel::new(
                    fixture_cones.len(),
                    right,
                    (whole.0 - middle, whole.1 - middle),
                    finest,
                    (&cells, face.cells.len()),
                    footprint.clone(),
                ));
                fixture_cones.push(FixtureCone {
                    position,
                    range: luminaire.range,
                    direction,
                    cos_beam: luminaire.cos_beam,
                    color,
                    intensity: intensity * luminaire.gain / count,
                    cos_field: luminaire.cos_field,
                    gobo: head_state.gobo.min(2),
                    gobo_rotation: head_state.gobo_rotation,
                    haze_gain: 1.0,
                    lens: Lens {
                        radius: ((lit.1 - lit.0) / 2.0).length().max(0.0025),
                    },
                });
            }
            continue;
        }

        if def.drive() == Drive::Hue {
            // A lamp: its globe glows and it lights the room around it, as
            // wide as a cone goes, from the middle of the globe. Its strobe
            // is gated in the bridge's frames, so the picture flashes as
            // the lamp does and no faster.
            let head_state = state(&fixture.id, 0).unwrap_or(DARK);
            let intensity = head_state.dimmer
                * luma_scene::strobe::gain_stepped(
                    head_state.strobe,
                    moment.slice,
                    luma_scene::strobe::HUE_FRAME_S,
                );
            let colour = Vec3::from(head_state.color);
            draws.extend(crate::hue_housing::draws(
                def,
                base,
                &mut bank,
                Some(&EditorObject::Fixture(fixture.id.clone())),
                colour * intensity * 5.0,
            ));
            fixture_shadow_capacity_hint = fixture_shadow_capacity_hint
                .saturating_add(1)
                .min(MAX_FIXTURE_CONES);
            if intensity > min_light && fixture_cones.len() < MAX_FIXTURE_CONES {
                let cone = cone_from_opening(luminaire_for(def, None));
                // A mounted fixture shines along the mount normal, `-Y` here.
                let direction = base.transform_vector3(Vec3::NEG_Y).normalize_or_zero();
                fixture_cones.push(FixtureCone {
                    position: base
                        .transform_point3(Vec3::NEG_Y * crate::hue_housing::globe_centre_m(def)),
                    range: cone.range,
                    direction,
                    cos_beam: cone.cos_beam,
                    color: colour,
                    intensity: intensity * cone.gain,
                    cos_field: cone.cos_field,
                    gobo: 0,
                    gobo_rotation: 0.0,
                    haze_gain: 1.0,
                    lens: Lens::POINT,
                });
            }
            continue;
        }

        if is_procedural(def) {
            // A procedural housing is authored front-facing: its emitters sit on the
            // `+depth` face and its pixel grid is `width x height`. A mounted
            // fixture emits along the mount normal (`-Z` in data space, `-Y`
            // here). Turning the housing a quarter turn about its own X is what
            // reconciles the two — once, here, where the bar is drawn, rather
            // than as a second rest axis in `beam_direction`. Everything below
            // (body, pixel quads, cone origins) hangs off the turned frame, so
            // the emitters and the beam cannot disagree.
            draws.extend(housing_draws(
                def,
                &fixture.fixture_path,
                base,
                [0.0, 0.0],
                lib,
                &mut bank,
                Some(EditorObject::Fixture(fixture.id.clone())),
            )?);
            let base = base * Mat4::from_rotation_x(std::f32::consts::FRAC_PI_2);
            let head_count = def.head_count(&fixture.mode_name).max(1);
            fixture_shadow_capacity_hint = fixture_shadow_capacity_hint
                .saturating_add(head_count)
                .min(MAX_FIXTURE_CONES);
            let pixels = pixel_positions(def, head_count);
            let dims = def.dimensions_m();

            let pixels_per_head = pixels.len() as f32 / head_count as f32;
            let (layout_w, layout_h) = layout_of(def, head_count);
            let quad = bank.insert(format!("::bar-pixel:{}", fixture.fixture_path), || {
                plane_mesh(
                    dims[0] / layout_w as f32 * 0.9,
                    dims[1] / layout_h as f32 * 0.9,
                )
            });

            for (i, local) in pixels.iter().enumerate() {
                let head = ((i as f32 / pixels_per_head) as usize).min(head_count - 1);
                let head_state = state(&fixture.id, head).unwrap_or(DARK);
                let intensity = exposed(head_state);
                draws.push(Draw {
                    mesh: quad,
                    textures: MaterialTextures::default(),
                    model: base * Mat4::from_translation(*local),
                    material: Material {
                        emissive: Vec3::from(head_state.color) * intensity * 5.0,
                        ..crate::materials::LED_FACE
                    },
                    editor_object: Some(EditorObject::Fixture(fixture.id.clone())),
                });
            }

            // One haze cone per *head* (not per pixel), fired from the middle
            // pixel of that head's run, each with its share of the bar's
            // light: the heads together are the bar, no more.
            let cone = cone_from_opening(Luminaire {
                field_angle_deg: PIXEL_FIELD_DEG,
                lumens: output_lumens(def, model_kind(def))
                    / luma_scene::luminaire::LUMENS_PER_UNIT
                    / head_count as f32,
            });
            // Each pixel is its own emitter behind its own optic.
            let lens = pixel_lens(def, dims[0] / layout_w as f32, dims[1] / layout_h as f32);
            let dir = beam_direction(Some(def), fixture.rot, None);
            for head in 0..head_count {
                let idx = ((head as f32 * pixels_per_head + pixels_per_head / 2.0) as usize)
                    .min(pixels.len() - 1);
                let position = base.transform_point3(pixels[idx]);
                if fixture_cones.len() >= MAX_FIXTURE_CONES {
                    break;
                }
                let head_state = state(&fixture.id, head).unwrap_or(DARK);
                let intensity = exposed(head_state);
                if intensity <= min_light {
                    continue;
                }
                fixture_cones.push(FixtureCone {
                    position,
                    range: cone.range,
                    direction: dir,
                    cos_beam: cone.cos_beam,
                    color: Vec3::from(head_state.color),
                    intensity: intensity * cone.gain,
                    cos_field: cone.cos_field,
                    gobo: head_state.gobo.min(2),
                    gobo_rotation: head_state.gobo_rotation,
                    haze_gain: 1.0,
                    lens,
                });
            }
            continue;
        }

        // No mesh for this type — a laser projector, say: its dimension box,
        // as the placement ghost already shows it. Its light, if any, is
        // drawn by its own pass.
        let Some(kind) = model_kind(def) else {
            draws.extend(housing_draws(
                def,
                &fixture.fixture_path,
                base,
                [0.0, 0.0],
                lib,
                &mut bank,
                Some(EditorObject::Fixture(fixture.id.clone())),
            )?);
            continue;
        };
        if matches!(kind, ModelKind::Hazer | ModelKind::Smoke) {
            hazers.push(Hazer {
                position: base.transform_point3(Vec3::Z * 0.2),
                // It has no beam: it throws the way its body faces, its
                // front in three space.
                direction: base.transform_vector3(Vec3::Z).normalize_or_zero(),
            });
        }
        let potential_cone = kind
            .emits_beam()
            .then(|| cone_from_opening(luminaire_for(def, Some(kind))));
        if potential_cone.is_some() {
            fixture_shadow_capacity_hint = fixture_shadow_capacity_hint
                .saturating_add(1)
                .min(MAX_FIXTURE_CONES);
        }
        let head_state = state(&fixture.id, 0).unwrap_or(DARK);
        let intensity = exposed(head_state);
        // The body itself is `housing_draws`' — one implementation for the
        // room and the placement ghost.
        draws.extend(housing_draws(
            def,
            &fixture.fixture_path,
            base,
            head_state.position,
            lib,
            &mut bank,
            Some(EditorObject::Fixture(fixture.id.clone())),
        )?);
        let mesh_rel = format!("bodies/{}", kind.mesh());
        let glb = lib.get(&mesh_rel)?;
        // The same articulated worlds the body was drawn with, to seat the
        // lens on the drawn head.
        let worlds = housing_worlds(glb, def, kind, base, head_state.position);

        if !kind.emits_beam() || intensity <= min_light || fixture_cones.len() >= MAX_FIXTURE_CONES
        {
            continue;
        }
        let cone = potential_cone.expect("beam emitters resolve a potential cone");
        let direction = beam_direction(Some(def), fixture.rot, Some(head_state.position));
        fixture_cones.push(FixtureCone {
            position: lens_centre(glb, &worlds, def, base, direction),
            range: cone.range,
            direction,
            cos_beam: cone.cos_beam,
            color: Vec3::from(head_state.color),
            intensity: intensity * cone.gain,
            cos_field: cone.cos_field,
            gobo: head_state.gobo.min(2),
            gobo_rotation: head_state.gobo_rotation,
            haze_gain: 1.0,
            lens: lens_for(def, Some(kind)),
        });
    }

    // The room's own rig, hung after the show's so a venue at the cone cap
    // loses house lamps before it loses a beam: the house is context, and a
    // beam that vanished would be a lie about the score.
    let lit_room = scene.render.house.and_then(|environment| {
        let bounds = scene.room_bounds();
        let ceiling = match scene.render.walls() {
            Some([_, _, height]) => crate::house::Ceiling::Flat(height),
            None => lib.modelled_ceiling(scene, bounds),
        };
        if environment.has_house() {
            let potential = crate::house::lamps(
                luma_scene::environment::VenueEnvironment::indoor(1.0),
                bounds,
                &ceiling,
            );
            fixture_shadow_capacity_hint = fixture_shadow_capacity_hint
                .saturating_add(potential.len())
                .min(MAX_FIXTURE_CONES);
        }
        let lamps = crate::house::lamps(environment, bounds, &ceiling);
        for lamp in &lamps {
            if fixture_cones.len() >= MAX_FIXTURE_CONES {
                break;
            }
            fixture_cones.push(lamp.cone());
        }
        // The lamps' bodies hang there whether they are lit or not.
        if let Some(pendant) = lib.fixture(crate::house::PENDANT) {
            let (back, worlds) = luma_scene::library::aimed(&pendant, &[], [0.0; 2]);
            let hung = to_world * three_pose_from_data([0.0; 3], [0.0; 3]) * back;
            if let Some((face, along)) = luminaire_face(&pendant, &worlds) {
                let area = crate::library_housing::emitting_area(&pendant, &worlds, 0, along);
                let beam = crate::house::Lamp::beam(hung.transform_vector3(along).normalize());
                let reach = crate::library_housing::reach(&pendant, &worlds, along);
                let mouth = face + along * (reach - face.dot(along));
                for (i, at) in crate::house::rig(environment, bounds, &ceiling)
                    .into_iter()
                    .enumerate()
                {
                    // The lamp is at the body's mouth, on the beam's axis:
                    // its light leaves the body, and lights none of it.
                    let base = Mat4::from_translation(at - hung.transform_point3(mouth)) * hung;
                    let lit = lamps.get(i).filter(|_| area > 0.0);
                    draws.extend(crate::library_housing::draws(
                        &pendant,
                        crate::house::LAMP_KEY,
                        base,
                        &worlds,
                        lib,
                        &mut bank,
                        None,
                        |_, material| {
                            if let Some(lamp) = lit {
                                material.emissive = lamp.face_radiance(area);
                                material.beam = Some(beam);
                            }
                        },
                    ));
                }
            }
        }
        crate::house::glow(environment, bounds)
    });

    let mut bodies = crate::cables::Bodies::default();
    let first_piece = draws.len();
    for piece in &scene.pieces {
        // Attached pieces arrive already flattened into world poses (see
        // `flatten_pieces` app-side), so a piece's pose here is never relative
        // to another piece's.
        let root = to_world
            * three_pose_from_data(piece.pos, piece.rot)
            * Mat4::from_scale(Vec3::splat(piece.scale));
        let object = Some(EditorObject::StagePiece(piece.id.clone()));
        let placed = draws.len();
        draws.extend(piece_draws(&piece.geometry, root, lib, &mut bank, object)?);
        if scene.render.show_cables {
            match &piece.geometry {
                // A model keeps its own measure. Its vertices can be millions,
                // too many to read every frame.
                Geometry::Model(Model {
                    glb: Some(glb),
                    placement,
                    ..
                }) => {
                    let (min, max) = glb.bounds();
                    bodies.add_box(Aabb::new(min, max).transformed(root * placement.matrix()));
                }
                // Measured off the draws rather than the catalog: an
                // assembly's real extent is its parts at their layout
                // transforms, which is exactly what was just built.
                _ => bodies.add(&draws[placed..], bank.meshes(), lib),
            }
        }
    }

    // The shake turns only what this frame sees; the stored camera and the
    // orbit pivot are the caller's and stay put.
    let camera = crate::footage::turned(
        Camera {
            eye: world_from_three(Vec3::from(scene.camera.position)),
            target: world_from_three(Vec3::from(scene.camera.target)),
            fov_y_deg: scene.render.fov,
        },
        crate::footage::shake(&scene.render.look.footage, &moment),
    );

    // The glass and the cables are transparent, so they trail every
    // opaque draw, in the paint order `Transparent` declares. A fixture's own
    // lens stays opaque: its lit face is painted on it.
    let mut glass: Vec<Draw> = draws
        .extract_if(first_piece.., |draw| draw.material.glass.is_some())
        .collect();
    glass.sort_by_key(|draw| {
        let far = (draw_middle(draw, bank.meshes()) - camera.eye).length();
        std::cmp::Reverse((far * 1e3) as u64)
    });
    let mut transparent = vec![Transparent::Glass; glass.len()];
    draws.extend(glass);
    if let Some(cables) = bodies.mesh() {
        transparent.push(Transparent::Cables);
        // World space, hence the identity model: the drops were solved from
        // the pieces' world boxes, and posing them back through a piece's
        // frame would be a round trip with nothing at the far end.
        let mesh = bank.insert(cables.key.clone(), || cables);
        draws.push(Draw {
            mesh,
            textures: MaterialTextures::default(),
            model: Mat4::IDENTITY,
            material: Material::default(),
            editor_object: None,
        });
    }

    // The pivot is measured here, where the mesh library is, and travels on the
    // frame: the widget's position and the picker's must be one number, or the
    // gizmo is drawn somewhere the pointer cannot find it.
    let gizmo_pivot = scene
        .editing
        .then(|| crate::overlay::pivot(scene, lib, to_world))
        .flatten();
    // The floor's markings are painted first, on a quad lifted a couple of
    // millimetres so it never fights the ground it lies on.
    let mut overlays: Vec<Overlay> = crate::overlay::floor_marks(
        &scene.render,
        floor,
        to_world
            * Mat4::from_translation(Vec3::new(0.0, 0.002, 0.0))
            * Mat4::from_rotation_x(-std::f32::consts::FRAC_PI_2),
    )
    .collect();
    overlays.extend(crate::overlay::build(
        scene,
        definitions,
        &camera,
        to_world,
        gizmo_pivot,
        lib,
        &mut bank,
    ));

    let environment = scene
        .render
        .environment
        .probe
        .as_ref()
        .map(|probe| {
            Ok::<_, anyhow::Error>(EnvironmentImage {
                key: probe.asset.clone(),
                image: lib.environment(&probe.asset)?.clone(),
                intensity: probe.intensity.max(0.0),
                rotation: probe.rotation_deg.to_radians(),
                visible: probe.visible,
            })
        })
        .transpose()?;

    // The GPU concatenates all distinct meshes into two buffers.
    // A per-file limit alone cannot guarantee either one fits.
    let mut vertices = 0u64;
    let mut indices = 0u64;
    for mesh in bank.meshes() {
        vertices += std::mem::size_of_val(&*mesh.vertices) as u64;
        indices += std::mem::size_of_val(&*mesh.indices) as u64;
    }
    anyhow::ensure!(
        vertices.max(indices) <= 256 * 1024 * 1024,
        "The rig has too much geometry to draw"
    );

    let mut frame = Frame {
        meshes: bank.meshes,
        images: bank.images,
        draws,
        transparent,
        gizmo_pivot,
        fixture_cones,
        panels,
        lasers: Vec::new(),
        crowd: Vec::new(),
        hazers,
        fixture_shadow_capacity_hint,
        fixture_surface_lighting: scene.render.fixture_surface_lighting,
        fixture_shadows: scene.render.fixture_shadows,
        geometry_shadows: scene.render.geometry_shadows,
        cluster_debug: scene.render.cluster_debug,
        bounce: scene.render.bounce,
        clear_color: Vec3::from(scene.render.environment.background),
        room: lit_room,
        // Under a sky the fill is the sky itself, arriving as an image-based
        // probe the renderer builds from the same tables the background comes
        // from. A flat ambient term on top of it would be the room lit twice.
        ambient: if sky.is_some() {
            Vec3::ZERO
        } else {
            Vec3::from(scene.render.environment.ambient_color)
                * scene.render.environment.ambient_intensity.max(0.0)
        },
        environment: if sky.is_some() { None } else { environment },
        directional: sky.map_or_else(
            || sun_from(scene),
            |sky| {
                // Below the horizon the transmittance table has already taken
                // the sun to nothing; there is no key light at twilight, only
                // the sky.
                (sky.sun_radiance.max_element() > 1e-3).then_some(DirectionalLight {
                    direction: sky.sun_direction,
                    radiance: sky.sun_radiance,
                    shadow_eye: sky.sun_direction * 244.0_f32.sqrt(),
                    shadows: true,
                    shadow_softness: 1.0,
                })
            },
        ),
        sky,
        haze_density: if scene.render.haze.enabled {
            haze_density
        } else {
            0.0
        },
        haze_appearance: scene.render.haze.appearance.sanitized(),
        walls: scene.render.walls().map(|_| scene.room_bounds()),
        haze_bounds: {
            let room = scene.room_bounds();
            if scene.render.walls().is_some() {
                // The walls hold the haze: it ends at them.
                room
            } else {
                let centre = if room.is_empty() {
                    glam::Vec3::ZERO
                } else {
                    room.center()
                };
                let size = if room.is_empty() {
                    glam::Vec3::ZERO
                } else {
                    room.size()
                };
                let half =
                    (size * 0.5 + glam::Vec3::splat(8.0)).max(glam::Vec3::new(16.0, 16.0, 12.0));
                luma_scene::Aabb::new(centre - half, centre + half)
            }
        },
        haze_steps: scene.render.haze.steps,
        haze_resolution: scene.render.haze.resolution,
        quality: scene.render.quality,
        time,
        still: false,
        debug_view: scene.render.debug_view,
        look: scene.render.look,
        camera,
        overlays,
        floor: floor_surface,
    };
    frame.open_room_to_camera();
    Ok(frame)
}

/// Split out because [`build_with`] now chooses between this and the sun the
/// atmosphere derives, and an inline `map_or_else` over thirty lines hides
/// which of the two a frame is actually lit by.
fn sun_from(scene: &Scene) -> Option<DirectionalLight> {
    scene.render.sun.and_then(|sun| {
        let direction = Vec3::from(sun.direction).normalize_or_zero();
        (direction != Vec3::ZERO && sun.intensity > 0.0).then_some(DirectionalLight {
            direction,
            radiance: Vec3::from(sun.color).max(Vec3::ZERO) * sun.intensity,
            shadow_eye: scene
                .render
                .golden_shadow_eye
                .map_or(direction * 244.0_f32.sqrt(), Vec3::from),
            shadows: sun.shadows,
            shadow_softness: if sun.shadow_softness.is_finite() {
                sun.shadow_softness.clamp(0.0, 3.0)
            } else {
                1.0
            },
        })
    })
}

const DARK: PrimitiveState = PrimitiveState {
    dimmer: 0.0,
    color: [0.0; 3],
    strobe: 0.0,
    position: [0.0; 2],
    gobo: 0,
    gobo_rotation: 0.0,
};

fn layout_of(def: &Definition, head_count: usize) -> (u32, u32) {
    let layout = def.physical.as_ref().and_then(|p| p.layout.as_ref());
    let (w, h) = layout.map_or((1, 1), |l| (l.width.max(1), l.height.max(1)));
    if w == 1 && h == 1 && head_count > 1 {
        (head_count as u32, 1)
    } else {
        (w, h)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::scene_desc::{CameraPose, Fixture, Piece, RenderSettings};
    use luma_scene::{
        definition::Mode,
        environment::{VenueEnvironment, VenueHaze},
    };

    fn definition(kind: &str, mode: &str, heads: usize) -> Definition {
        Definition {
            built: None,
            imported: None,
            kind: kind.into(),
            modes: vec![Mode {
                name: mode.into(),
                heads: vec![serde_json::Value::Null; heads],
            }],
            physical: None,
        }
    }

    fn fixture(id: &str, path: &str, mode: &str) -> Fixture {
        Fixture {
            id: id.into(),
            fixture_path: path.into(),
            mode_name: mode.into(),
            pos: [0.0, 0.0, 3.0],
            rot: [0.0; 3],
            aim: [0.0; 2],
        }
    }

    fn scene(fixtures: Vec<Fixture>) -> Scene {
        let mut render = RenderSettings::dark_stage(50.0, 1.0);
        render.show_floor = false;
        render.show_cables = false;
        render.show_gizmos = false;
        Scene {
            id: "shadow-capacity-hint".into(),
            times: vec![0.0],
            camera: CameraPose {
                position: [0.0, 5.0, 8.0],
                target: [0.0; 3],
            },
            editing: false,
            aim_arrows: false,
            render,
            selected_fixture_ids: Vec::new(),
            editor: Default::default(),
            fixtures,
            pieces: Vec::new(),
            state: BTreeMap::new(),
        }
    }

    fn library() -> Library {
        Library::new(luma_scene::meshes_root())
    }

    fn lit() -> PrimitiveState {
        PrimitiveState {
            dimmer: 1.0,
            color: [1.0; 3],
            strobe: 0.0,
            position: [0.0; 2],
            gobo: 0,
            gobo_rotation: 0.0,
        }
    }

    /// Importing measures the model, and its vertices are dropped after that,
    /// so only the measure can have hung it.
    #[test]
    fn a_flown_model_hangs_by_its_measured_box() {
        const SPEAKER: &str = "stage_lab/speaker_dbr15.glb";
        let mut library = library();
        let file = std::fs::read(luma_scene::meshes_root().join(SPEAKER)).unwrap();
        let mut glb = luma_scene::mesh::import::from_slice(&file).unwrap().glb;
        for primitive in &mut glb.primitives {
            primitive.vertices = Arc::from([]);
        }
        let mut cables = |geometry: Geometry, show_cables: bool| -> Vec<Vec3> {
            let mut scene = scene(Vec::new());
            scene.render.show_cables = show_cables;
            scene.pieces = vec![Piece {
                id: "flown".into(),
                geometry,
                kind: String::new(),
                pos: [1.0, 2.0, 4.0],
                rot: [0.0, 0.0, 0.5],
                scale: 1.0,
            }];
            let frame = build(&scene, &Definitions::new(), 0.0, &mut library).unwrap();
            let mesh = frame.meshes.iter().find(|m| m.key.starts_with("::cables"));
            mesh.map_or_else(Vec::new, |mesh| {
                mesh.vertices.iter().map(|v| v.position.into()).collect()
            })
        };
        let model = Geometry::Model(Model::new(
            luma_scene::asset::FileHash::of(b"speaker").into(),
            Some(Arc::new(glb)),
        ));
        let shipped = cables(Geometry::mesh(SPEAKER), true);
        let imported = cables(model.clone(), true);
        assert!(!shipped.is_empty());
        assert_eq!(imported.len(), shipped.len());
        for (a, b) in imported.iter().zip(&shipped) {
            assert!(a.distance(*b) < 1e-3, "{a} {b}");
        }
        assert!(cables(model, false).is_empty());
    }

    #[test]
    fn a_camera_outside_a_room_sees_into_it() {
        let mut scene = scene(Vec::new());
        scene.render = RenderSettings::room(
            VenueEnvironment::indoor(1.0),
            VenueHaze::default(),
            50.0,
            1.0,
        );
        let panels = |frame: &Frame| {
            let hidden = frame.transparent.iter();
            let hidden = hidden.filter(|kind| **kind == Transparent::HiddenWall);
            frame.draws[..frame.draws.len() - hidden.count()]
                .iter()
                .filter(|draw| frame.meshes[draw.mesh].key.starts_with(ROOM_PANEL))
                .count()
        };
        let mut library = library();
        let open = build(&scene, &Definitions::new(), 0.0, &mut library).unwrap();
        assert_eq!(panels(&open), 0, "a room with no size has no walls");

        scene.render.room = Some([10.0, 8.0, 5.0]);
        // Built from inside, two metres up in the middle (three space).
        scene.camera.position = [0.0, 2.0, 0.0];
        let mut seen_from = |eye: Vec3| {
            let mut frame = build(&scene, &Definitions::new(), 0.0, &mut library).unwrap();
            let inside = panels(&frame);
            frame.camera.eye = eye;
            frame.open_room_to_camera();
            (inside, panels(&frame))
        };
        let (inside, beside) = seen_from(Vec3::new(30.0, 1.0, 2.0));
        assert_eq!(inside, 5);
        assert_eq!(beside, inside - 1, "the wall on the camera's side is open");
        let (_, above) = seen_from(Vec3::new(1.0, 1.0, 40.0));
        assert_eq!(above, inside - 1, "the ceiling is open from above");

        // Open air has no walls, whatever size the venue kept.
        scene.render = RenderSettings::room(
            VenueEnvironment::outdoor(30.0),
            VenueHaze::default(),
            50.0,
            1.0,
        );
        scene.render.room = Some([10.0, 8.0, 5.0]);
        let outdoors = build(&scene, &Definitions::new(), 0.0, &mut library).unwrap();
        assert_eq!(panels(&outdoors), 0);
    }

    #[test]
    fn room_panels_fade_as_they_turn_edge_on_to_a_camera_outside() {
        let mut scene = scene(Vec::new());
        scene.render = RenderSettings::room(
            VenueEnvironment::indoor(1.0),
            VenueHaze::default(),
            50.0,
            1.0,
        );
        // Ten wide, eight deep, five high: x ±5, y ±4, z 0 to 5 in the world.
        scene.render.room = Some([10.0, 8.0, 5.0]);
        scene.camera.position = [0.0, 2.0, 0.0];
        let mut library = library();
        let mut frame = build(&scene, &Definitions::new(), 0.0, &mut library).unwrap();
        // The wall at x = 5, which faces back along x.
        let wall = |frame: &Frame| {
            frame
                .draws
                .iter()
                .find(|draw| {
                    frame.meshes[draw.mesh].key.starts_with(ROOM_PANEL)
                        && draw.model.transform_vector3(Vec3::Z).x < -0.9
                })
                .map(|draw| frame.shown(draw))
                .unwrap()
        };

        // In front of the room, sliding across until level with the wall.
        let sweep: Vec<f32> = (0..=25)
            .map(|step| {
                frame.camera.eye = Vec3::new(-20.0 + step as f32, -30.0, 3.0);
                wall(&frame)
            })
            .collect();
        assert_eq!(sweep[0], 1.0, "seen squarely, the wall is whole");
        assert_eq!(*sweep.last().unwrap(), 0.0, "edge on, it is gone");
        assert!(
            sweep.windows(2).all(|pair| pair[1] <= pair[0]),
            "it only fades as it turns: {sweep:?}"
        );
        assert!(
            sweep.iter().any(|&shown| shown > 0.0 && shown < 1.0),
            "it fades rather than switching: {sweep:?}"
        );

        // Inside, beside the same wall at a grazing angle, it is a wall.
        frame.camera.eye = Vec3::new(4.9, -3.9, 2.0);
        assert_eq!(wall(&frame), 1.0);
        // A step out through the front wall changes it only a little.
        frame.camera.eye = Vec3::new(4.9, -4.05, 2.0);
        assert!(wall(&frame) > 0.9);

        // Fading, it is painted after the room and kept out of its depth.
        frame.camera.eye = Vec3::new(0.0, -30.0, 3.0);
        let partial = wall(&frame);
        assert!(partial > 0.0 && partial < 1.0, "{partial}");
        let before = frame.draws.len();
        frame.open_room_to_camera();
        assert_eq!(frame.draws.len(), before);
        let opaque = frame.draws.len() - frame.transparent.len();
        assert!(frame.draws[opaque..]
            .iter()
            .zip(&frame.transparent)
            .any(|(draw, kind)| *kind == Transparent::FadingWall
                && draw.model.transform_vector3(Vec3::Z).x < -0.9));
    }

    #[test]
    fn shadow_capacity_hint_is_independent_of_output_and_house_level() {
        let definitions = Definitions::from([
            ("bar".into(), definition("LED Bar (Pixels)", "Three", 3)),
            ("par".into(), definition("Color Changer", "One", 0)),
        ]);
        let mut scene = scene(vec![
            fixture("bar", "bar", "Three"),
            fixture("par", "par", "One"),
        ]);
        let mut library = library();

        let dark = build(&scene, &definitions, 0.0, &mut library).unwrap();
        assert!(dark.fixture_cones.is_empty());
        assert_eq!(dark.fixture_shadow_capacity_hint, 4);

        for head in 0..3 {
            scene.state.insert(format!("bar:{head}"), lit());
        }
        scene.state.insert("par:0".into(), lit());
        let lit = build(&scene, &definitions, 0.0, &mut library).unwrap();
        assert_eq!(lit.fixture_cones.len(), 4);
        assert_eq!(
            lit.fixture_shadow_capacity_hint,
            dark.fixture_shadow_capacity_hint
        );

        for state in scene.state.values_mut() {
            state.strobe = 1.0;
        }
        // A display frame that lies wholly in the gate's off time draws no
        // cone: find one at the fastest strobe rather than assume the clock.
        let off = (1..2000_u16)
            .map(|k| f32::from(k) * 0.001)
            .find(|&t| luma_scene::strobe::gain(1.0, Moment::at(f64::from(t)).slice) == 0.0)
            .expect("the fastest strobe has a frame wholly off");
        let strobed = build(&scene, &definitions, off, &mut library).unwrap();
        assert!(strobed.fixture_cones.is_empty());
        assert_eq!(
            strobed.fixture_shadow_capacity_hint,
            dark.fixture_shadow_capacity_hint
        );

        scene.state.clear();
        scene.render = RenderSettings::room(
            VenueEnvironment::indoor(0.0),
            VenueHaze::default(),
            50.0,
            1.0,
        );
        let house_dark = build(&scene, &definitions, 0.0, &mut library).unwrap();
        scene.render = RenderSettings::room(
            VenueEnvironment::indoor(1.0),
            VenueHaze::default(),
            50.0,
            1.0,
        );
        let house_lit = build(&scene, &definitions, 0.0, &mut library).unwrap();
        assert!(house_dark.fixture_cones.is_empty());
        assert!(!house_lit.fixture_cones.is_empty());
        assert_eq!(
            house_dark.fixture_shadow_capacity_hint,
            house_lit.fixture_shadow_capacity_hint
        );
    }

    /// Caching a fixture's shadow map across frames rests on "the
    /// light-emitting point does not move under pan/tilt". With the lens seated on the head's front
    /// face, the point that holds still is the head's **tilt pivot**: the lens
    /// sits a fixed distance in front of it on the beam axis and the virtual
    /// apex a fixed distance behind the lens on the same axis. Pivot, apex,
    /// lens and every point of the axis stay collinear — an offset *along*
    /// the ray — so an apex-anchored shadow cache keys on the
    /// pivot and derives lens and apex from the aim.
    #[test]
    fn the_tilt_pivot_holds_still_and_lens_and_apex_ride_the_beam_axis() {
        let definitions = Definitions::from([("head".into(), definition("Moving Head", "One", 1))]);
        let mut scene = scene(vec![fixture("head", "head", "One")]);
        let mut library = library();
        let mut pivots = Vec::new();
        let mut reach = Vec::new();
        for [pan, tilt] in [[0.0, 0.0], [90.0, 45.0], [-170.0, 120.0], [33.0, -80.0]] {
            scene.state.insert(
                "head:0".into(),
                PrimitiveState {
                    position: [pan, tilt],
                    ..lit()
                },
            );
            let frame = build(&scene, &definitions, 0.0, &mut library).unwrap();
            let cone = frame.fixture_cones[0];
            assert!(cone.lens.radius > 0.0, "a moving head has a lens");
            let back = cone.position - cone.apex();
            assert!((back.length() - cone.lens_distance()).abs() < 1e-5);
            assert!(
                back.normalize().dot(cone.direction) > 0.999_999,
                "the apex is behind the lens on the beam axis"
            );
            let def = &definitions["head"];
            let base = Mat4::from_mat3(three_to_world_basis())
                * three_pose_from_data(scene.fixtures[0].pos, scene.fixtures[0].rot);
            let glb = library.get("bodies/moving_head.glb").unwrap();
            let worlds = housing_worlds(glb, def, ModelKind::MovingHead, base, [pan, tilt]);
            let pivot = worlds[glb.node_index("head").unwrap()].transform_point3(Vec3::ZERO);
            let front = cone.position - pivot;
            assert!(
                front.normalize().dot(cone.direction) > 0.9999,
                "lens ahead of the pivot"
            );
            pivots.push(pivot);
            reach.push(front.length());
        }
        assert!(
            pivots.windows(2).all(|p| p[0].distance(p[1]) < 1e-5),
            "the tilt pivot is pan/tilt-invariant: {pivots:?}"
        );
        assert!(
            reach.windows(2).all(|p| (p[0] - p[1]).abs() < 1e-5),
            "the lens keeps its distance from the pivot: {reach:?}"
        );
    }

    #[test]
    fn the_drawn_head_turns_with_its_beam_and_carries_the_lens() {
        let mut def = definition("Moving Head", "One", 1);
        def.physical = Some(luma_scene::definition::Physical {
            dimensions: Some(luma_scene::definition::Dimensions {
                width: 405.0,
                height: 450.0,
                depth: 330.0,
            }),
            layout: None,
            lens: None,
            bulb: None,
        });
        let mut library = library();
        let glb = library.get("bodies/moving_head.glb").unwrap();
        let head = glb.node_index("head").unwrap();
        let mut offsets = Vec::new();
        for rot in [[0.0, 0.0, 0.0], [0.4, -0.3, 1.1]] {
            let base = Mat4::from_mat3(three_to_world_basis())
                * three_pose_from_data([1.0, 2.0, 5.0], rot);
            for pan_tilt in [[0.0, 0.0], [90.0, 45.0], [-170.0, 120.0], [33.0, -80.0]] {
                let worlds = housing_worlds(glb, &def, ModelKind::MovingHead, base, pan_tilt);
                let beam = beam_direction(Some(&def), rot, Some(pan_tilt));
                let facing = worlds[head].transform_vector3(Vec3::NEG_Y).normalize();
                assert!(
                    facing.dot(beam) > 0.9999,
                    "head faces {facing:?}, beam {beam:?} at {pan_tilt:?} rot {rot:?}"
                );
                let pivot = worlds[head].transform_point3(Vec3::ZERO);
                let lens = lens_centre(glb, &worlds, &def, base, beam);
                let offset = lens - pivot;
                assert!(
                    offset.normalize().dot(beam) > 0.9999,
                    "the lens is on the axis"
                );
                offsets.push(offset.length());
            }
        }
        assert!(
            offsets.windows(2).all(|p| (p[0] - p[1]).abs() < 1e-4),
            "{offsets:?}"
        );
        // The front face is past the pivot and inside the 450 mm body.
        assert!(offsets[0] > 0.0 && offsets[0] < 0.45, "{offsets:?}");

        def.physical.as_mut().unwrap().lens = Some(luma_scene::definition::Lens {
            degrees_min: 3.8,
            degrees_max: 3.8,
            radius_m: None,
            offset_m: Some(0.25),
        });
        let base = Mat4::from_mat3(three_to_world_basis());
        let worlds = housing_worlds(glb, &def, ModelKind::MovingHead, base, [10.0, 20.0]);
        let beam = beam_direction(Some(&def), [0.0; 3], Some([10.0, 20.0]));
        let pivot = worlds[head].transform_point3(Vec3::ZERO);
        let lens = lens_centre(glb, &worlds, &def, base, beam);
        assert!((lens - (pivot + beam * 0.25)).length() < 1e-5);
    }

    #[test]
    fn a_pixel_bar_head_uses_its_cell_lens() {
        let definitions =
            Definitions::from([("bar".into(), definition("LED Bar (Pixels)", "Three", 3))]);
        let mut scene = scene(vec![fixture("bar", "bar", "Three")]);
        for head in 0..3 {
            scene.state.insert(format!("bar:{head}"), lit());
        }
        let frame = build(&scene, &definitions, 0.0, &mut library()).unwrap();
        // The 300 mm default housing split into three 100 x 300 mm cells: a
        // pixel optic, not a third of the bar.
        assert_eq!(frame.fixture_cones.len(), 3);
        for cone in &frame.fixture_cones {
            assert!((cone.lens.radius - 0.015).abs() < 1e-5);
        }
    }

    #[test]
    fn shadow_capacity_hint_excludes_missing_unsupported_and_beamless_fixtures() {
        let definitions = Definitions::from([
            (
                "unsupported".into(),
                definition("Laser Projector", "One", 1),
            ),
            ("hazer".into(), definition("Hazer", "One", 1)),
        ]);
        let scene = scene(vec![
            fixture("missing", "missing", "One"),
            fixture("unsupported", "unsupported", "One"),
            fixture("hazer", "hazer", "One"),
        ]);
        let frame = build(&scene, &definitions, 0.0, &mut library()).unwrap();
        assert!(frame.fixture_cones.is_empty());
        assert_eq!(frame.fixture_shadow_capacity_hint, 0);
    }

    /// A laser projector has no bundled mesh, and used to be skipped
    /// outright: placed, it vanished from the room while its ghost showed a
    /// box. It draws its body, built from its dimensions, and no cone.
    #[test]
    fn a_laser_projector_draws_its_body_and_no_cone() {
        let definitions =
            Definitions::from([("laser".into(), definition("Laser Projector", "One", 1))]);
        let scene = scene(vec![fixture("laser", "laser", "One")]);
        let frame = build(&scene, &definitions, 0.0, &mut library()).unwrap();
        let bodies = frame
            .draws
            .iter()
            .filter(|d| d.editor_object == Some(EditorObject::Fixture("laser".into())))
            .count();
        assert!(bodies > 1, "a chassis and what is on it");
        assert!(frame.fixture_cones.is_empty());
    }

    #[test]
    fn a_hue_light_glows_and_lights_the_room_when_lit() {
        // As the built-in definition has it: a lamp's size and its throw.
        let mut lamp = definition(luma_scene::definition::HUE_LIGHT, "Bulb", 0);
        lamp.physical = Some(luma_scene::definition::Physical {
            dimensions: Some(luma_scene::definition::Dimensions {
                width: 60.0,
                height: 110.0,
                depth: 60.0,
            }),
            layout: None,
            lens: Some(luma_scene::definition::Lens {
                degrees_min: 80.0,
                degrees_max: 80.0,
                radius_m: None,
                offset_m: None,
            }),
            bulb: None,
        });
        let definitions = Definitions::from([("builtin:hue-light".into(), lamp)]);
        let mut scene = scene(vec![fixture("lamp", "builtin:hue-light", "Bulb")]);
        let glow = |frame: &Frame| {
            frame
                .draws
                .iter()
                .filter(|d| d.editor_object == Some(EditorObject::Fixture("lamp".into())))
                .map(|d| d.material.emissive.max_element())
                .fold((0, 0.0_f32), |(parts, glow), e| (parts + 1, glow.max(e)))
        };
        let dark = build(&scene, &definitions, 0.0, &mut library()).unwrap();
        assert!(glow(&dark).0 > 1, "a cap and a globe");
        assert_eq!(glow(&dark).1, 0.0);
        assert!(dark.fixture_cones.is_empty());

        scene.state.insert("lamp:0".into(), lit());
        let lit = build(&scene, &definitions, 0.0, &mut library()).unwrap();
        assert_eq!(glow(&lit).0, glow(&dark).0, "the same body");
        assert!(glow(&lit).1 > 0.0);
        let [cone] = lit.fixture_cones[..] else {
            panic!("one light, not {}", lit.fixture_cones.len());
        };
        // Wider than any stage beam, and from ahead of the mount.
        let par = cone_from_opening(luminaire_for(&definition("Color Changer", "One", 0), None));
        assert!(cone.cos_field < par.cos_field);
        let mount = dark
            .draws
            .iter()
            .find(|d| d.editor_object.is_some())
            .unwrap();
        let ahead = cone.position - mount.model.transform_point3(Vec3::ZERO);
        assert!(ahead.dot(cone.direction) > 0.0);
    }

    #[test]
    fn shadow_capacity_hint_tracks_fixture_addition_and_clamps_to_shader_limit() {
        let definitions = Definitions::from([
            ("par".into(), definition("Color Changer", "One", 0)),
            ("bar".into(), definition("LED Bar (Pixels)", "Three", 3)),
            (
                "huge".into(),
                definition("LED Bar (Pixels)", "Huge", MAX_FIXTURE_CONES + 1),
            ),
        ]);
        let mut scene = scene(Vec::new());
        let mut library = library();
        assert_eq!(
            build(&scene, &definitions, 0.0, &mut library)
                .unwrap()
                .fixture_shadow_capacity_hint,
            0
        );
        scene.fixtures.push(fixture("par", "par", "One"));
        assert_eq!(
            build(&scene, &definitions, 0.0, &mut library)
                .unwrap()
                .fixture_shadow_capacity_hint,
            1
        );
        scene.fixtures.push(fixture("bar", "bar", "Three"));
        assert_eq!(
            build(&scene, &definitions, 0.0, &mut library)
                .unwrap()
                .fixture_shadow_capacity_hint,
            4
        );
        scene.fixtures.push(fixture("huge", "huge", "Huge"));
        let capped = build(&scene, &definitions, 0.0, &mut library).unwrap();
        assert!(capped.fixture_cones.is_empty());
        assert_eq!(capped.fixture_shadow_capacity_hint, MAX_FIXTURE_CONES);
    }
}
