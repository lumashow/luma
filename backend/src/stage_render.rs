//! # Why this lives here and not in the visualizer
//!
//! A venue's 3D description is *database shape brought into renderer shape*:
//! [`PatchedFixture`] rows and solved venue nodes become [`scene_desc::Fixture`]
//! and [`scene_desc::Piece`], and a
//! [`UniverseState`] key becomes a head's [`scene_desc::PrimitiveState`]. That
//! translation belongs next to the models it reads, so the desktop viewport and
//! an agent's offscreen frame describe the same room the same way rather than
//! twice.
//!
//! The parent chain is not flattened here, or anywhere else in this crate:
//! [`crate::venue_graph`] solves the venue and this module reads poses
//! off the result. `app/crates/stage/src/visualizer.rs` shares
//! [`VenueGeometry::scene`]'s inputs through the same path, so there is one
//! answer to "where is the booth" rather than two.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, LazyLock, OnceLock};

use glam::{DMat4, Mat4, Vec3};
use luma_mvr::Mvr;
use luma_render::frame::Moment;
use luma_render::scene_desc::{self, RenderSettings};
use luma_render::{assets, build_frame_at, footage, Renderer, DEFAULT_SUBFRAMES};
use luma_scene::catalog::{model_hash, mvr_object};
use luma_scene::coords;
use luma_scene::environment::{VenueEnvironment, VenueHaze};
use luma_scene::mesh::import::{self, Budget};
use luma_scene::mesh::{box_mesh, Glb, Material, Placed};
use luma_scene::strobe::Slice;
use luma_scene::venue::ResolvedVenue;
use luma_scene::{Camera, View, Viewfinder};

use crate::database::local;
use crate::database::local::venue_access::{AuthorizedVenue, Read, VenueAccess, VenueResource};
use crate::fixtures::engine::requests;
use crate::fixtures::light::{CellLight, ModeLight};
use crate::models::fixtures::{FixtureDefinition, PatchedFixture};
use crate::models::selection::Selection;
use crate::models::universe::{PrimitiveState, UniverseState};
use crate::models::venue_graph::ResolvedNode;
use crate::mvr_import;
use crate::services::groups::{self, ResolvedFixture};
use crate::sync::venue_files::{FileHash, VenueFiles};

/// Vertical field of view every derived camera uses. Matches the desktop
/// viewport, so `view="front"` offscreen is the pose the operator would see.
pub const FOV_Y_DEG: f32 = 50.0;

/// Haze march resolution for offscreen frames. Full rate: an offscreen render
/// is not on a frame budget, and the haze is most of what a beam *is*.
const HAZE_RESOLUTION: f32 = 1.0;

/// The room is lit by the venue's own environment and by nothing else. The
/// *default* environment is indoor with the house at full, so an offscreen
/// frame shows the room unless someone turned the house down on purpose.
fn offscreen_render(environment: VenueEnvironment, haze: VenueHaze) -> RenderSettings {
    RenderSettings::room(environment, haze, FOV_Y_DEG, HAZE_RESOLUTION)
}

/// Largest offscreen frame an agent may ask for, per side. Mirrors the figure
/// cap in `luma_exec.figures`, so a rendered stage and a matplotlib figure are
/// bounded by the same number.
pub const MAX_DIMENSION: u32 = 2000;

/// The stage-piece kinds that stand in for "where the operator is", best first.
/// Only [`View::Dj`] reads it.
const BOOTH_KINDS: [&str; 3] = ["dj_booth", "cdj", "mixer"];

/// The three halves are only meaningful together — fixtures without their
/// definitions are not a partial rig, they are positions with no geometry — so
/// they are loaded and carried as one value.
pub struct VenueGeometry {
    /// Every patched fixture, in patch order. The **patch**: what exists, how
    /// it is addressed, what mode it is in. Where it is comes from `venue`.
    pub fixtures: Vec<PatchedFixture>,
    pub venue: ResolvedVenue,
    /// Keyed by `fixture_path`. A path whose bundle no longer resolves is
    /// absent rather than an error: a venue can outlive a fixture bundle.
    pub definitions: HashMap<String, FixtureDefinition>,
    /// Read off the venue record with the rest of it, so one snapshot answers
    /// where everything is *and* what it is seen by. A caller taking a picture
    /// under different light overwrites this before calling [`Self::scene`] —
    /// that is a camera setting, not an edit, and it never reaches the record.
    pub environment: VenueEnvironment,
    /// Read off the venue record with the environment, and for the same reason:
    /// an offscreen frame of a hazy room has to be hazy, or the picture an
    /// agent reasons about is not the picture the operator is looking at.
    pub haze: VenueHaze,
    pub lasers: crate::laser::LaserRig,
    /// Whose files [`Self::load_models`] reads.
    pub venue_id: String,
    /// The venue's imported models, by [`scene_desc::Model::hash`], once
    /// [`Self::load_models`] has read them.
    pub models: VenueModels,
}

impl VenueGeometry {
    pub async fn load(
        pool: &sqlx::SqlitePool,
        files: &VenueFiles,
        resources_root: &Path,
        venue_id: &str,
    ) -> Result<Self, String> {
        let mut access = VenueAccess::<Read>::read(pool, VenueResource::Venue(venue_id))
            .await
            .map_err(|error| format!("the venue is not available: {error}"))?;
        let mut geometry = Self::read(&mut access, resources_root).await?;
        drop(access);
        geometry.load_models(files).await;
        Ok(geometry)
    }

    /// Read the rows only. Call [`Self::load_models`] after releasing the access.
    /// Using the access the caller already holds means a reader
    /// that also resolves a selection sees one venue snapshot rather than two.
    pub async fn read(
        access: &mut VenueAccess<'_, Read>,
        resources_root: &Path,
    ) -> Result<Self, String> {
        let venue_record = local::venues::get_venue(access).await?;
        let (environment, haze) = (venue_record.environment, venue_record.haze);
        let fixtures = local::fixtures::get_patched_fixtures(access).await?;
        let venue = crate::venue_graph::resolved(access, resources_root).await?;
        let mut definitions = HashMap::new();
        for path in fixtures
            .iter()
            .map(|fixture| fixture.fixture_path.clone())
            .collect::<BTreeSet<_>>()
        {
            if let Ok(definition) = crate::fixtures::definition(resources_root, &path) {
                definitions.insert(path, (*definition).clone());
            }
        }
        let lasers =
            crate::laser::LaserRig::read(access, &fixtures, |path| definitions.get(path), &venue)
                .await?;
        Ok(Self {
            fixtures,
            venue,
            definitions,
            environment,
            haze,
            lasers,
            venue_id: access.venue_id().to_string(),
            models: BTreeMap::new(),
        })
    }

    /// [`load_models`] for the venue's pieces, so [`Self::pieces`] draws them.
    pub async fn load_models(&mut self, files: &VenueFiles) {
        let refs = self
            .venue
            .poses()
            .filter(|pose| pose.is_drawn_as_piece())
            .filter_map(|pose| pose.catalog_ref.clone())
            .collect();
        self.models = load_models(files, &self.venue_id, refs).await.0;
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.fixtures.is_empty() && self.venue.poses().count() <= 1
    }

    /// The camera pose is left at the origin and unused: a derived view is a
    /// function of the framing and of the frame's aspect ratio, so it is
    /// resolved by [`render_rgba`] and installed on the built frame.
    #[must_use]
    pub fn scene(
        &self,
    ) -> (
        scene_desc::Scene,
        BTreeMap<String, luma_scene::definition::Definition>,
    ) {
        let mut render = offscreen_render(self.environment, self.haze);
        if let Some(root) = self
            .venue
            .poses()
            .find(|pose| pose.kind == luma_scene::venue::NodeKind::Venue)
        {
            render.room = luma_scene::venue::room_size(&root.params)
                .map(|size| size.map(|metres| metres as f32));
            render.wall_shade = luma_scene::venue::wall_shade(&root.params);
        }
        let definitions: BTreeMap<String, luma_scene::definition::Definition> = self
            .definitions
            .iter()
            .map(|(path, def)| (path.clone(), def.into()))
            .collect();
        let scene = scene_desc::Scene {
            id: "venue".into(),
            times: Vec::new(),
            camera: scene_desc::CameraPose {
                position: [0.0; 3],
                target: [0.0; 3],
            },
            editing: false,
            aim_arrows: false,
            render,
            selected_fixture_ids: Vec::new(),
            editor: Default::default(),
            // A fixture whose definition did not resolve has no mesh and no
            // cone, and one nobody has placed has nowhere to be, so both are
            // left out rather than drawn as a guess at the origin.
            fixtures: self
                .fixtures
                .iter()
                .filter(|f| definitions.contains_key(&f.fixture_path))
                .filter_map(|f| {
                    let pose = self.venue.pose(&f.id)?;
                    let (pos, rot) = pose.data_pose();
                    Some(scene_desc::Fixture {
                        id: f.id.clone(),
                        fixture_path: f.fixture_path.clone(),
                        mode_name: f.mode_name.clone(),
                        pos: pos.map(|v| v as f32),
                        rot: rot.map(|v| v as f32),
                        aim: luma_scene::venue::ANGLE_PARAMS
                            .map(|key| pose.params.get(key, 0.0) as f32),
                    })
                })
                .collect(),
            pieces: self.pieces(),
            state: BTreeMap::new(),
        };
        (scene, definitions)
    }

    #[must_use]
    pub fn show_scene(
        &self,
        settings: &crate::settings::AppSettings,
    ) -> (
        scene_desc::Scene,
        BTreeMap<String, luma_scene::definition::Definition>,
    ) {
        let (mut scene, definitions) = self.scene();
        let render = &mut scene.render;
        render.look = scene_desc::Look::stored(&settings.stage_look);
        render.quality = scene_desc::Quality::High;
        render.geometry_shadows = true;
        render.show_grid = false;
        render.show_gizmos = false;
        (scene, definitions)
    }

    /// How many cells (heads) `fixture` has: what `"<id>:<cell>"` counts.
    #[must_use]
    pub fn cells(&self, fixture: &PatchedFixture) -> usize {
        self.definitions
            .get(&fixture.fixture_path)
            .and_then(|def| def.modes.iter().find(|m| m.name == fixture.mode_name))
            .map_or(1, |mode| mode.heads.len().max(1))
    }

    #[must_use]
    pub fn lights(&self) -> StageLights {
        StageLights::new(&self.fixtures, &self.definitions)
    }

    /// A whole booth beats a loose `cdj`, which beats a `mixer`: a booth
    /// with decks in it is where the operator stands, and a mixer alone is
    /// the fallback. Returned in render-world
    /// space (Z-up), which is the space [`Camera::for_view`] works in.
    #[must_use]
    pub fn booth(&self) -> Option<Vec3> {
        BOOTH_KINDS.iter().find_map(|kind| {
            let pose = self
                .venue
                .poses()
                .find(|pose| catalog_kind(pose.catalog_ref.as_deref()) == *kind)?;
            let (pos, _) = pose.data_pose();
            Some(coords::world_from_data(Vec3::new(
                pos[0] as f32,
                pos[1] as f32,
                pos[2] as f32,
            )))
        })
    }

    #[must_use]
    pub fn pieces(&self) -> Vec<scene_desc::Piece> {
        self.venue
            .poses()
            .filter_map(|pose| piece_of(&ResolvedNode::from(pose)))
            .filter_map(|mut piece| {
                if let scene_desc::Geometry::Model(model) = &mut piece.geometry {
                    if let Some(glb) = self.models.get(&model.hash) {
                        model.glb = glb.clone();
                    }
                    // A group in an imported scene is no object: without this
                    // the camera and the house lights would make room for it.
                    if model.glb.is_none() && mvr_object(&model.hash).is_some() {
                        return None;
                    }
                }
                Some(piece)
            })
            .collect()
    }
}

/// A missing key can be retried. A present key with no mesh is settled,
/// even when an entire archive contains only groups and lights.
pub type VenueModels = BTreeMap<String, Option<Arc<Glb>>>;

/// The models `refs` name, by [`scene_desc::Model::hash`]: the hash of a
/// `glb:` ref, or the whole of an `mvr:` one. Other refs are passed over. What
/// this device lacks is downloaded; what cannot be had is logged and absent,
/// and the flag says that some geometry was lost that way.
pub async fn load_models(
    files: &VenueFiles,
    venue_id: &str,
    refs: Vec<String>,
) -> (VenueModels, bool) {
    let mut hashes = BTreeSet::new();
    // Per archive, the ref of each object wanted of it, by UUID.
    let mut scenes: BTreeMap<FileHash, BTreeMap<String, String>> = BTreeMap::new();
    for catalog_ref in refs {
        if let Some(Ok(hash)) = model_hash(&catalog_ref).map(str::parse::<FileHash>) {
            hashes.insert(hash);
        } else if let Some((archive, object)) = mvr_object(&catalog_ref) {
            if let Ok(archive) = archive.parse() {
                let object = object.to_string();
                scenes
                    .entry(archive)
                    .or_default()
                    .insert(object, catalog_ref);
            }
        }
    }

    let mut lost = false;
    let mut paths = Vec::new();
    for hash in hashes {
        match files.fetch(venue_id, &hash).await {
            Ok(path) => paths.push((hash, path)),
            Err(error) => {
                lost = true;
                log::warn!("[stage] model {hash} is not drawn: {error}");
            }
        }
    }
    let mut archives = Vec::new();
    for (archive, objects) in scenes {
        match files.fetch(venue_id, &archive).await {
            Ok(path) => archives.push((archive, path, objects)),
            Err(error) => {
                lost = true;
                log::warn!("[stage] scene {archive} is not drawn: {error}");
            }
        }
    }
    tokio::task::spawn_blocking(move || {
        // Standalone models and archives draw on the same venue budget.
        let mut budget = Budget::default();
        let mut models = BTreeMap::new();
        for (hash, path) in paths {
            let model = std::fs::File::open(path)
                .map_err(|e| e.to_string())
                .and_then(|file| import::read(file, &mut budget).map_err(|e| format!("{e:#}")));
            let model =
                model.map_err(|error| log::warn!("[stage] model {hash} is not drawn: {error}"));
            lost |= model.is_err();
            models.insert(hash.to_string(), model.ok().map(|m| Arc::new(m.glb)));
        }
        for (archive, path, objects) in archives {
            let result = scene_models(&archive, &path, &objects, &mut budget, &mut lost);
            // A failed download can be retried. Decoding the same archive
            // on each pose edit cannot make it fit the budget.
            models.extend(objects.into_values().map(|key| (key, None)));
            match result {
                Ok(found) => {
                    models.extend(found.into_iter().map(|(key, model)| (key, Some(model))))
                }
                Err(error) => {
                    lost = true;
                    log::warn!("[stage] scene {archive} is not drawn: {error}");
                }
            }
        }
        (models, lost)
    })
    .await
    .unwrap_or_else(|error| {
        log::warn!("[stage] venue models are not drawn: {error}");
        (BTreeMap::new(), true)
    })
}

/// The models of the `objects` of one archive, by their refs. An object is its
/// meshes where the file places them. A fixture Luma has no definition for and
/// the file draws nothing for is a box, so that it is not lost. `lost` is set when
/// something the objects place is not drawn.
fn scene_models(
    archive: &FileHash,
    path: &Path,
    objects: &BTreeMap<String, String>,
    budget: &mut Budget,
    lost: &mut bool,
) -> Result<Vec<(String, Arc<Glb>)>, &'static str> {
    // The caller logs this error. Parser diagnostics can include object IDs.
    let bytes = std::fs::read(path).map_err(|_| "cannot read the file")?;
    let mvr = Mvr::read(bytes).map_err(|_| "invalid MVR archive")?;
    let plan = mvr_import::plan(&mvr).map_err(|_| "cannot resolve scene objects")?;
    let scene =
        mvr_import::meshes::meshes(&mvr, &plan).map_err(|_| "cannot load scene geometry")?;
    let wanted = |node: usize| objects.get(&plan.nodes[node].object.uuid);
    // The archive may lack models of objects no longer in the venue.
    if !scene.missing.is_empty() {
        let missing = mvr_import::meshes::missing(&mvr, &plan, |node| wanted(node).is_some())
            .map_err(|_| "cannot resolve scene geometry")?;
        if !missing.is_empty() {
            *lost = true;
            log::warn!("[stage] scene {archive} lacks {} models", missing.len());
        }
    }
    // By file and whether mirrored: each file is decoded once, and wound the
    // other way at most once.
    type Source = (usize, bool);
    let mut decoded: HashMap<Source, Option<(String, Glb)>> = HashMap::new();
    let mut copies: BTreeMap<usize, Vec<(Source, Mat4)>> = BTreeMap::new();
    let mut skipped = 0;
    for instance in scene.instances.iter().filter(|i| wanted(i.node).is_some()) {
        let at = DMat4::from(instance.transform).as_mat4();
        // Scaled to nothing along some axis, it has no side to light.
        if !at.is_finite() || !at.inverse().is_finite() {
            continue;
        }
        let file = instance.file;
        let name = &scene.files[file].name;
        let mirrored = at.determinant() < 0.0;
        decoded.entry((file, false)).or_insert_with(|| {
            let glb = scene.decode(file, budget);
            let glb = glb.map_err(|error| log::warn!("[stage] {error}")).ok()?;
            Some((format!("mvr:{archive}/{name}"), glb))
        });
        if mirrored && !decoded.contains_key(&(file, true)) {
            let turned = decoded[&(file, false)].as_ref().and_then(|(key, glb)| {
                budget
                    .mirror(glb)
                    .map_err(|error| log::warn!("[stage] {name}: {error}"))
                    .ok()?;
                Some((format!("{key} mirrored"), glb.mirrored()))
            });
            decoded.insert((file, true), turned);
        }
        let key = (file, mirrored);
        let Some((_, glb)) = &decoded[&key] else {
            *lost = true;
            continue;
        };
        match budget.draw(glb, at) {
            Ok(()) => copies.entry(instance.node).or_default().push((key, at)),
            Err(error) => {
                if skipped == 0 {
                    log::warn!("[stage] {name}: {error}");
                }
                skipped += 1;
            }
        }
    }
    if skipped > 0 {
        *lost = true;
        log::warn!("[stage] scene {archive} skipped {skipped} model instances");
    }

    let mut models = Vec::new();
    for (node, planned) in plan.nodes.iter().enumerate() {
        let Some(catalog_ref) = wanted(node) else {
            continue;
        };
        let model = if let Some(copies) = copies.get(&node) {
            Glb::assembled(copies.iter().filter_map(|(source, at)| {
                let (key, model) = decoded[source].as_ref()?;
                Some(Placed {
                    model,
                    key,
                    at: *at,
                })
            }))
        } else if planned.fixture.is_some() {
            unsupported_fixture()
        } else {
            continue;
        };
        models.push((catalog_ref.clone(), Arc::new(model)));
    }
    Ok(models)
}

/// An orange box, lit from within so that a dark room shows it.
fn unsupported_fixture() -> Glb {
    let material = Material {
        base_color: Vec3::new(0.8, 0.25, 0.0),
        emissive: Vec3::new(0.2, 0.06, 0.0),
        ..Material::default()
    };
    Glb::solid(box_mesh(Vec3::splat(0.3)), material)
}

/// One solved node as the piece the renderer draws, or `None` when the pose is
/// a frame rather than an object — the room, a fixture with a definition (drawn
/// from [`scene_desc::Scene::fixtures`]), an array anchor, a node with no geometry
/// (see [`luma_render::scene_desc::Geometry::of`] for a `catalog_ref` the catalog does
/// not hold). Which of those it is, is
/// [`luma_scene::venue::NodePose::is_drawn_as_piece`]'s answer, carried across
/// the boundary as [`ResolvedNode::drawn_as_piece`].
///
/// Takes the wire projection rather than a [`luma_scene::venue::NodePose`]
/// because the desktop viewport only ever sees a venue from the far side of
/// the dispatch boundary, and "what a solved node looks like to the renderer"
/// has to have one answer for the viewport and the offscreen path both. The
/// scene *settings* differ between them; the geometry must not.
#[must_use]
pub fn piece_of(node: &ResolvedNode) -> Option<scene_desc::Piece> {
    if !node.drawn_as_piece {
        return None;
    }
    let geometry = if let Some(catalog_ref) = node.catalog_ref.as_deref() {
        let params: luma_scene::venue::Params = node
            .params
            .iter()
            .map(|(key, value)| (key.clone(), *value))
            .collect();
        scene_desc::Geometry::of(catalog_ref, &params)?
    } else {
        // Of these only a light is drawn.
        static STAND_IN: LazyLock<Arc<Glb>> = LazyLock::new(|| Arc::new(unsupported_fixture()));
        scene_desc::Geometry::Model(scene_desc::Model {
            hash: "stand-in".into(),
            glb: Some(STAND_IN.clone()),
        })
    };
    Some(scene_desc::Piece {
        id: node.id.clone(),
        geometry,
        kind: catalog_kind(node.catalog_ref.as_deref()).to_string(),
        pos: node.position.map(|v| v as f32),
        rot: node.rotation.map(|v| v as f32),
        // Uniform, and the catalog has no scaled variant: a piece that is not
        // its own size is not something the palette can describe.
        scale: 1.0,
    })
}

#[must_use]
/// Read off [`luma_scene::catalog`] rather than stored, so it cannot drift
/// from the catalog.
fn catalog_kind(catalog_ref: Option<&str>) -> &'static str {
    catalog_ref
        .and_then(luma_scene::catalog::piece)
        .map_or("", |p| p.kind.as_str())
}

/// What the stage draws for a rig: each library fixture's mode light, so a
/// frame shows the light its channels make rather than the light its cells
/// ask for. Built once per patch.
#[derive(Debug, Clone, Default)]
pub struct StageLights {
    library: HashMap<String, std::sync::Arc<ModeLight>>,
}

impl StageLights {
    /// The library fixtures among `fixtures`, each with its patched mode's
    /// light. A fixture whose definition or mode no longer resolves draws as
    /// its cells ask.
    #[must_use]
    pub fn new(
        fixtures: &[PatchedFixture],
        definitions: &HashMap<String, FixtureDefinition>,
    ) -> Self {
        let library = fixtures
            .iter()
            .filter_map(|fixture| {
                let light = definitions
                    .get(&fixture.fixture_path)?
                    .library
                    .as_ref()?
                    .light
                    .get(&fixture.mode_name)?;
                Some((fixture.id.clone(), light.clone()))
            })
            .collect();
        Self { library }
    }

    #[must_use]
    pub fn frame<'a>(&self, state: Option<&'a UniverseState>, slice: Slice) -> FrameLights<'a> {
        let cells = state
            .map(|state| {
                self.library
                    .iter()
                    .filter_map(|(id, light)| {
                        let requests = requests(state, id, light.cells());
                        if requests.is_empty() {
                            return None;
                        }
                        let realized = light.realize(&requests, 1.0, slice);
                        let positions = (0..light.cells())
                            .map(|cell| light.position(cell, &requests))
                            .collect();
                        Some((id.clone(), (light.emit(&realized), positions)))
                    })
                    .collect()
            })
            .unwrap_or_default();
        FrameLights { state, cells }
    }
}

pub struct FrameLights<'a> {
    state: Option<&'a UniverseState>,
    /// The library fixtures' cells, by fixture id: the light each gives and
    /// where its mode's motors put it, `[pan, tilt]` degrees.
    cells: HashMap<String, (Vec<CellLight>, Vec<[f32; 2]>)>,
}

impl FrameLights<'_> {
    /// One head's state. A library fixture's cell is the light it gives,
    /// strobing only where its own shutter flashes it (a strobe the engine
    /// gates is already in its brightness), turned where its mode's motors
    /// put it. Any other head is its primitive
    /// as asked: the eval engine keys a single-head fixture by its bare id
    /// and a multi-head one by `"<id>:<head>"`, and both answer here, so the
    /// renderer need not know which it has.
    #[must_use]
    pub fn primitive(&self, id: &str, head: usize) -> Option<scene_desc::PrimitiveState> {
        let state = self.state?;
        if let Some((cells, positions)) = self.cells.get(id) {
            let cell = cells.get(head)?;
            let peak = cell.rgb.iter().copied().fold(0.0_f32, f32::max);
            return Some(scene_desc::PrimitiveState {
                dimmer: peak,
                color: if peak > 0.0 {
                    cell.rgb.map(|v| v / peak)
                } else {
                    [0.0; 3]
                },
                strobe: cell.own_strobe,
                position: positions[head],
                gobo: 0,
                gobo_rotation: 0.0,
            });
        }
        let p = state
            .primitives
            .get(&format!("{id}:{head}"))
            .or_else(|| state.primitives.get(id))?;
        // The renderer works in linear light with sRGB primaries and presents
        // it in sRGB, SDR or HDR alike; a wider color is mapped into sRGB by
        // the same rule a fixture's emitters use.
        let (color, dimmer) = luma_patterns::color_space::Gamut::SRGB
            .split(p.color.map(f64::from), f64::from(p.dimmer));
        Some(scene_desc::PrimitiveState {
            dimmer: dimmer as f32,
            color: color.map(|v| v as f32),
            strobe: p.strobe,
            position: p.position,
            // Fixture wheel slots are not in `UniverseState` yet. Open is the
            // explicit identity until that evaluated-state contract grows them.
            gobo: 0,
            gobo_rotation: 0.0,
        })
    }
}

/// `selection` resolved in the venue behind `access` and drawn as a highlight
/// ([`highlight_state`]). The one way a highlight is made, so the fixture
/// picker and the agent's `venue.render` light the same heads for the same
/// selection.
pub async fn highlight(
    resource_path: &Path,
    access: &mut impl AuthorizedVenue,
    selection: &Selection,
) -> Result<UniverseState, String> {
    let resolved = groups::resolve_selection(resource_path, access, selection).await?;
    Ok(highlight_state(&resolved))
}

const MARKED: PrimitiveState = PrimitiveState {
    dimmer: 1.0,
    color: [1.0, 1.0, 1.0],
    strobe: 0.0,
    position: [0.0, 0.0],
    speed: 0.0,
    aim: None,
};

/// A highlight needs nothing from the renderer because it is not an annotation
/// drawn over a frame — it is a frame. The same editor-lit path that shows what
/// a score does at `t` shows what a selection covers, so there is one way a
/// venue is pictured, not two.
///
/// A whole-fixture match is stored under the bare fixture id, which is
/// [`FrameLights::primitive`]'s "every head of this fixture" key — so no head count is
/// needed to expand one. An unmatched head has no entry at all, and a head with
/// no state is drawn dark.
#[must_use]
fn highlight_state(resolved: &[ResolvedFixture]) -> UniverseState {
    let members: Vec<Marked> = resolved
        .iter()
        .map(|entry| Marked {
            fixture: entry.fixture.id.clone(),
            heads: entry.heads.clone(),
        })
        .collect();
    highlight_members(&members)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Marked {
    pub fixture: String,
    pub heads: Option<Vec<usize>>,
}

#[must_use]
pub fn highlight_members(members: &[Marked]) -> UniverseState {
    let mut primitives = HashMap::new();
    for entry in members {
        match &entry.heads {
            None => {
                primitives.insert(entry.fixture.clone(), MARKED);
            }
            Some(heads) => {
                for head in heads {
                    primitives.insert(format!("{}:{head}", entry.fixture), MARKED);
                }
            }
        }
    }
    UniverseState {
        primitives,
        lasers: Vec::new(),
    }
}

/// Owned rather than borrowed because the frame is built and rendered on the
/// renderer's own thread — see [`render_png`].
pub struct Shot {
    pub aim: Aim,
    pub booth: Option<Vec3>,
    /// Evaluated light state. `None` draws the rig unlit.
    pub state: Option<UniverseState>,
    /// Clock value handed to the renderer, in seconds.
    pub time: f32,
    /// Frame size in pixels. Both sides are clamped to [`MAX_DIMENSION`].
    pub size: (u32, u32),
    pub lasers: crate::laser::LaserRig,
    pub lights: StageLights,
}

/// Installs the camera: the view is fitted against the scene's own
/// [`scene_desc::Scene::framing`] at this frame's aspect ratio, so the same
/// `view` frames a small rig and a large one the same way.
///
/// Blocks until the frame is back. Call it from a blocking context.
pub fn render_rgba(
    scene: scene_desc::Scene,
    definitions: BTreeMap<String, luma_scene::definition::Definition>,
    shot: Shot,
    meshes_root: PathBuf,
) -> Result<(Vec<u8>, u32, u32), String> {
    let sequence = Sequence::install(
        scene,
        definitions,
        shot.lasers,
        shot.lights,
        meshes_root,
        shot.aim,
        shot.booth,
        (
            shot.size.0.clamp(1, MAX_DIMENSION),
            shot.size.1.clamp(1, MAX_DIMENSION),
        ),
    )?;
    let (width, height) = sequence.size();
    // A still is one moment; nothing before it is its predecessor.
    let rgba = sequence.frame(
        shot.state.as_ref(),
        shot.time,
        DEFAULT_SUBFRAMES,
        Continuity::Cut,
    )?;
    Ok((rgba, width, height))
}

/// The renderer's haze march is progressive — consecutive frames blend into a
/// shared history, which is how the live viewport gets a clean image out of two
/// samples per frame. A still, and any frame that must be a function of its own
/// `t` alone, is a [`Continuity::Cut`]. This picks between the renderer's two
/// entries; it is not an ordering rule the caller has to keep.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Continuity {
    Next,
    Cut,
}

/// One still is one install and one [`frame`](Self::frame); an animated
/// preview is one install and a frame per tick. The distinction matters
/// because the scene description and the definition table are the large half
/// of a frame request and neither depends on `t` — sending them per frame
/// would clone the whole room every tick.
///
/// The camera is settled at install: a named view is fitted to the geometry at
/// the aspect ratio, and neither depends on the clock.
///
/// Dropping uninstalls. Several sequences may be installed at once, so an
/// agent's still does not evict a recording in progress — though it does wait
/// its turn, one frame deep.
pub struct Sequence {
    id: u64,
    size: (u32, u32),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Aim {
    View(View),
    /// A camera exactly as the stage holds it — what its "Export camera"
    /// writes as `orbit`.
    Camera(Camera),
}

/// No chrome covers it, so a
/// fit gets the whole frame, except outdoors, where its top belongs to the
/// sky.
#[must_use]
pub fn viewfinder(scene: &scene_desc::Scene, size: (u32, u32)) -> Viewfinder {
    Viewfinder::new(FOV_Y_DEG, size.0 as f32 / size.1.max(1) as f32)
        .open_air(scene.render.sky.is_some())
}

impl Aim {
    /// `booth` is
    /// where the DJ stands; only [`View::Dj`] reads it.
    #[must_use]
    pub fn camera(
        self,
        scene: &scene_desc::Scene,
        definitions: &BTreeMap<String, luma_scene::definition::Definition>,
        booth: Option<Vec3>,
        size: (u32, u32),
    ) -> Camera {
        match self {
            Self::View(view) => Camera::for_view(
                view,
                &scene.framing(definitions),
                booth,
                &viewfinder(scene, size),
            ),
            Self::Camera(camera) => camera,
        }
    }
}

impl Sequence {
    /// `booth` is where the DJ
    /// stands; only [`View::Dj`] reads it.
    ///
    /// Both sides of `size` are at least one pixel; the size actually
    /// installed is [`Sequence::size`].
    #[allow(clippy::too_many_arguments)]
    pub fn install(
        scene: scene_desc::Scene,
        definitions: BTreeMap<String, luma_scene::definition::Definition>,
        lasers: crate::laser::LaserRig,
        lights: StageLights,
        meshes_root: PathBuf,
        aim: Aim,
        booth: Option<Vec3>,
        size: (u32, u32),
    ) -> Result<Self, String> {
        let size = (size.0.max(1), size.1.max(1));
        let camera = aim.camera(&scene, &definitions, booth, size);

        let id = NEXT_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        jobs()
            .send(Job::Install(Box::new(Installed {
                id,
                scene,
                definitions,
                lasers,
                lights,
                camera,
                size,
                meshes_root,
            })))
            .map_err(|_| "the offscreen renderer stopped".to_string())?;
        Ok(Self { id, size })
    }

    #[must_use]
    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    /// One frame, tightly packed sRGB RGBA8: [`Self::frame_at`] `state` at
    /// `time`, a display frame [`luma_render::footage::FRAME_S`] after the one
    /// before it.
    pub fn frame(
        &self,
        state: Option<&UniverseState>,
        time: f32,
        subframes: u32,
        continuity: Continuity,
    ) -> Result<Vec<u8>, String> {
        self.frame_at(
            state.cloned(),
            Moment::at(f64::from(time)),
            subframes,
            continuity,
        )
    }

    /// One frame of `state` drawn at `moment`, tightly packed sRGB RGBA8.
    /// Blocks until it is back. The moment is what live and recordings
    /// draw a frame at ([`footage::moment`]): its strobes flash when a flash
    /// begins in its slice of the clock.
    ///
    /// `continuity` says whether this frame carries on from the last one drawn
    /// through *any* sequence on the render thread — the haze history is the
    /// renderer's, not the sequence's. Getting it wrong costs image quality,
    /// never correctness: the renderer re-checks size, camera, cone geometry
    /// and clock, and drops a history that could not be this frame's past.
    pub fn frame_at(
        &self,
        state: Option<UniverseState>,
        moment: Moment,
        subframes: u32,
        continuity: Continuity,
    ) -> Result<Vec<u8>, String> {
        let (reply, answer) = mpsc::sync_channel(1);
        jobs()
            .send(Job::Frame {
                id: self.id,
                // Owned rather than borrowed: the frame is built on the
                // renderer's own thread, which outlives this call's stack.
                state,
                moment,
                subframes,
                continuity,
                reply,
            })
            .map_err(|_| "the offscreen renderer stopped".to_string())?;
        answer
            .recv()
            .map_err(|_| "the offscreen renderer stopped mid-frame".to_string())?
    }
}

impl Drop for Sequence {
    fn drop(&mut self) {
        let _ = jobs().send(Job::Uninstall(self.id));
    }
}

/// Encoding happens here rather than on the render thread: deflate is CPU work,
/// and the device should be free for the next frame while it runs.
pub fn render_png(
    scene: scene_desc::Scene,
    definitions: BTreeMap<String, luma_scene::definition::Definition>,
    shot: Shot,
    meshes_root: PathBuf,
) -> Result<Vec<u8>, String> {
    let (rgba, width, height) = render_rgba(scene, definitions, shot, meshes_root)?;
    luma_render::image_out::encode(&rgba, width, height)
        .map_err(|error| format!("could not encode the frame: {error}"))
}

struct Installed {
    id: u64,
    scene: scene_desc::Scene,
    /// Where the frame is seen from, in render-world space.
    ///
    /// Installed on the built [`luma_render::frame::Frame`] rather than on
    /// `scene.camera`: [`scene_desc::CameraPose`] is the Y-up three.js pose the
    /// golden catalogue is written in, and a derived camera has no business
    /// making a round trip through a mirror space to say where it is.
    camera: Camera,
    definitions: BTreeMap<String, luma_scene::definition::Definition>,
    lasers: crate::laser::LaserRig,
    lights: StageLights,
    size: (u32, u32),
    meshes_root: PathBuf,
}

/// wgpu's Metal surface types are neither `Send` nor `Sync`, so a [`Renderer`]
/// cannot be shared, moved between threads, or parked in a `static`. It is
/// therefore pinned to one thread that owns it for the life of the process, and
/// this is the message that thread takes. Creating a device and compiling the
/// pipelines is the entire cold cost of a render, so an agent asking for six
/// views in a row pays it once.
enum Job {
    /// Boxed because a `Frame` is a handful of words next to a whole venue, and
    /// the channel's element size is the larger of the two.
    Install(Box<Installed>),
    Frame {
        id: u64,
        state: Option<UniverseState>,
        moment: Moment,
        subframes: u32,
        continuity: Continuity,
        reply: mpsc::SyncSender<Result<Vec<u8>, String>>,
    },
    Uninstall(u64),
}

static NEXT_SEQUENCE: AtomicU64 = AtomicU64::new(0);

static JOBS: OnceLock<mpsc::SyncSender<Job>> = OnceLock::new();

/// Bounded at one: a second concurrent render waits rather than queueing
/// unboundedly behind a stuck GPU.
fn jobs() -> &'static mpsc::SyncSender<Job> {
    JOBS.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<Job>(1);
        std::thread::Builder::new()
            .name("luma-stage-render".into())
            .spawn(move || render_loop(&rx))
            .expect("the offscreen render thread could not be started");
        tx
    })
}

/// The device is created on the first job rather than at spawn so that a
/// machine with no usable adapter reports it to the agent that asked for a
/// picture, and can be retried.
fn render_loop(rx: &mpsc::Receiver<Job>) {
    let mut stage: Option<(Renderer, assets::Library, PathBuf)> = None;
    let mut installed: HashMap<u64, Installed> = HashMap::new();
    while let Ok(job) = rx.recv() {
        let (id, state, moment, subframes, continuity, reply) = match job {
            Job::Install(scene) => {
                installed.insert(scene.id, *scene);
                continue;
            }
            Job::Uninstall(id) => {
                installed.remove(&id);
                continue;
            }
            Job::Frame {
                id,
                state,
                moment,
                subframes,
                continuity,
                reply,
            } => (id, state, moment, subframes, continuity, reply),
        };
        let Some(scene) = installed.get(&id) else {
            // Only reachable if the handle outlived its own `Drop`, which it
            // cannot; answering rather than hanging the caller regardless.
            let _ = reply.send(Err("that sequence is no longer installed".into()));
            continue;
        };
        if stage
            .as_ref()
            .is_none_or(|(_, _, root)| *root != scene.meshes_root)
        {
            match Renderer::new() {
                Ok(renderer) => {
                    stage = Some((
                        renderer,
                        assets::Library::new(&scene.meshes_root),
                        scene.meshes_root.clone(),
                    ));
                }
                Err(error) => {
                    let _ = reply.send(Err(format!(
                        "no GPU device for offscreen rendering: {error}"
                    )));
                    continue;
                }
            }
        }
        let (renderer, library, _) = stage.as_mut().expect("the stage was just installed");
        let _ = reply.send(one_frame(
            renderer,
            library,
            scene,
            state.as_ref(),
            moment,
            subframes,
            continuity,
        ));
    }
}

fn one_frame(
    renderer: &mut Renderer,
    library: &mut assets::Library,
    scene: &Installed,
    state: Option<&UniverseState>,
    moment: Moment,
    subframes: u32,
    continuity: Continuity,
) -> Result<Vec<u8>, String> {
    let (width, height) = scene.size;
    let camera = luma_render::frame::Camera {
        eye: scene.camera.position(),
        target: scene.camera.target,
        fov_y_deg: scene.camera.fov_y_deg,
    };
    let lights = scene.lights.frame(state, moment.slice);
    let mut frame = build_frame_at(
        &scene.scene,
        &scene.definitions,
        &|id, head| lights.primitive(id, head),
        moment,
        library,
    )
    .map_err(|error| format!("could not assemble the frame: {error}"))?;
    if let Some(state) = state {
        frame.lasers = laser_scans(&scene.lasers, state, None, moment.time);
    }
    frame.camera = footage::turned(
        camera,
        footage::shake(&scene.scene.render.look.footage, &moment),
    );
    frame.open_room_to_camera();
    match continuity {
        Continuity::Next => renderer.render_next(&frame, width, height, subframes),
        Continuity::Cut => renderer.render(&frame, width, height, subframes),
    }
    .map_err(|error| format!("could not render the frame: {error}"))
}

/// Every projector's scan for `state`, in the renderer's world, at `clock`
/// seconds on the free-running clock: how far through its stream each
/// projector has got. The solve is the one a DAC would play, so the picture
/// is the output.
pub fn laser_scans(
    rig: &crate::laser::LaserRig,
    state: &UniverseState,
    testing: Option<&str>,
    clock: f64,
) -> Vec<luma_render::laser::LaserScan> {
    if rig.is_empty() {
        return Vec::new();
    }
    use crate::laser::Key;
    let world =
        |v: glam::DVec3| coords::three_to_world_basis() * coords::three_from_data(v.as_vec3());
    rig.solve_testing_at(state, testing, clock)
        .into_iter()
        .filter_map(|frame| {
            let projector = rig.projector(&frame.projector)?;
            let (basis, settings) = (projector.basis, &projector.settings);
            Some(luma_render::laser::LaserScan {
                origin: world(basis.origin),
                forward: world(basis.forward),
                right: world(basis.right),
                up: world(basis.up),
                half_angle: settings.reach() as f32,
                light: settings
                    .light()
                    .map(|diode| glam::Vec3::from(diode.map(|c| c as f32))),
                beam_m: (settings.get(Key::Beam) / 1e3) as f32,
                divergence: (settings.get(Key::Divergence) / 1e3) as f32,
                window: glam::Vec2::from(projector.window_m.map(|m| m as f32)),
                rate: frame.rate as f32,
                phase: (clock * f64::from(frame.rate)).rem_euclid(frame.points.len().max(1) as f64)
                    as f32,
                points: frame
                    .points
                    .iter()
                    .map(|p| luma_render::laser::LaserPoint {
                        x: p.x,
                        y: p.y,
                        rgb: p.rgb,
                    })
                    .collect(),
            })
        })
        .collect()
}

#[cfg(test)]
mod model_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::laser::{Basis, LaserRig, Projector, Settings};
    use crate::models::universe::PrimitiveState;
    use glam::DVec3;
    use luma_patterns::laser::{Draw, Layer, Point};
    use luma_scene::venue::NodeKind as VenueNodeKind;

    fn asked(
        state: Option<&UniverseState>,
        id: &str,
        head: usize,
    ) -> Option<scene_desc::PrimitiveState> {
        let still = Slice {
            open: 0.0,
            length: 0.0,
        };
        StageLights::default()
            .frame(state, still)
            .primitive(id, head)
    }

    fn patched(id: &str) -> PatchedFixture {
        PatchedFixture {
            id: id.into(),
            uid: None,
            venue_id: "venue".into(),
            universe: Some(1),
            address: Some(1),
            num_channels: 8,
            manufacturer: "test".into(),
            model: "test".into(),
            mode_name: "Standard".into(),
            fixture_path: "lib:test/fixture".into(),
            label: None,
            address_pinned: false,
        }
    }

    /// A whole-fixture match keys the bare id, which is what makes every head
    /// of it read as lit without the resolver ever naming a head count.
    #[test]
    fn a_whole_fixture_match_lights_every_head_it_has() {
        let state = highlight_state(&[ResolvedFixture {
            fixture: patched("mover"),
            heads: None,
        }]);
        for head in [0, 1, 7] {
            let lit = asked(Some(&state), "mover", head)
                .expect("a whole-fixture match answers for every head");
            assert!((lit.dimmer - 1.0).abs() < f32::EPSILON);
            assert_eq!(lit.color, [1.0, 1.0, 1.0]);
            assert!(lit.strobe.abs() < f32::EPSILON);
        }
        assert!(asked(Some(&state), "other", 0).is_none());
    }

    /// A partial match lights exactly the heads it names; the rest of the
    /// fixture stays dark, which is the whole point of drawing it.
    #[test]
    fn a_partial_match_leaves_the_unnamed_heads_dark() {
        let state = highlight_state(&[ResolvedFixture {
            fixture: patched("bar"),
            heads: Some(vec![1, 3]),
        }]);
        for head in [1, 3] {
            assert!(asked(Some(&state), "bar", head).is_some());
        }
        for head in [0, 2, 4] {
            assert!(asked(Some(&state), "bar", head).is_none());
        }
    }

    /// A selection that matched nothing draws an unlit room rather than
    /// falling back to the score — the answer "no heads" is a picture too.
    #[test]
    fn an_empty_match_lights_nothing() {
        let state = highlight_state(&[]);
        assert!(state.primitives.is_empty());
        assert!(asked(Some(&state), "anything", 0).is_none());
    }

    /// An array node is the seat, not a copy. The solve gives it a pose so a
    /// successful `array(...)` has a placement to report and a frame for a
    /// child to hang off; the renderer must still draw only the members, or
    /// there is a speaker standing inside the middle one.
    #[test]
    fn an_array_anchor_is_not_drawn_but_its_members_are() {
        use luma_scene::venue::{Edge, Node, Params, VenueGraph, FLOOR_SOCKET};

        let sockets =
            crate::venue_graph::sockets(Path::new("resources")).expect("the catalog resolves");
        let mut graph = VenueGraph::new(Node {
            id: "venue".into(),
            kind: VenueNodeKind::Venue,
            catalog_ref: None,
            label: None,
            params: Params::default(),
        });
        let mut params = Params::default();
        params.set("count", 3.0);
        params.set("span", 4.0);
        graph.insert(Node {
            id: "wall".into(),
            kind: VenueNodeKind::Array,
            catalog_ref: Some("stage_lab/speaker_dbr15.glb".into()),
            label: None,
            params,
        });
        graph
            .attach(
                "wall",
                Edge::mated("venue", "mount", FLOOR_SOCKET, 0.0),
                sockets,
            )
            .expect("speakers stand on the floor");
        let solved = luma_scene::venue::resolve(&graph, sockets);

        assert!(solved.pose("wall").is_some(), "the anchor is placed");
        let drawn: Vec<String> = solved
            .poses()
            .filter_map(|pose| piece_of(&ResolvedNode::from(pose)))
            .map(|piece| piece.id)
            .collect();
        assert_eq!(drawn, ["wall#0", "wall#1", "wall#2"]);
    }

    /// A row naming a piece this catalog does not hold is left out of the
    /// scene rather than handed to the frame builder as a GLB path to fail on,
    /// so one stale or mistyped row cannot blank the whole room.
    #[test]
    fn a_piece_the_catalog_does_not_hold_is_not_drawn() {
        let node = |catalog_ref: &str| ResolvedNode {
            id: catalog_ref.into(),
            kind: "piece".into(),
            catalog_ref: Some(catalog_ref.into()),
            label: None,
            parent_id: None,
            position: [0.0; 3],
            rotation: [0.0; 3],
            facing: [0.0, 0.0, -1.0],
            array_index: None,
            drawn_as_piece: true,
            params: BTreeMap::new(),
        };
        assert!(piece_of(&node("stage_lab/speaker_dbr15.glb")).is_some());
        assert!(piece_of(&node("stage_lab/truss_q30_1.22m.glb")).is_none());
        assert!(piece_of(&node("truss/stright")).is_none());
    }

    /// Building it the long way rather than by hand is the point: `booth()`
    /// reads poses, and a hand-made pose would be testing the test.
    fn venue(pieces: &[(&str, &str, [f64; 3])]) -> ResolvedVenue {
        use luma_scene::venue::{Edge, Node, Params, VenueGraph, FLOOR_SOCKET};

        let sockets =
            crate::venue_graph::sockets(Path::new("resources")).expect("the catalog resolves");
        let mut graph = VenueGraph::new(Node {
            id: "venue".into(),
            kind: VenueNodeKind::Venue,
            catalog_ref: None,
            label: None,
            params: Params::default(),
        });
        for (id, catalog_ref, pos) in pieces {
            let mut params = Params::default();
            // `v` is the floor socket's bitangent, which is data `-Y`.
            params.set("u", pos[0]);
            params.set("v", -pos[1]);
            params.set("trim", pos[2]);
            graph.insert(Node {
                id: (*id).into(),
                kind: VenueNodeKind::Piece,
                catalog_ref: Some((*catalog_ref).into()),
                label: None,
                params,
            });
            graph
                .attach(
                    id,
                    Edge::mated(
                        "venue",
                        // An assembly stands on its `bottom`; equipment on its `mount`.
                        if catalog_ref.starts_with("assembly/") {
                            "bottom"
                        } else {
                            "mount"
                        },
                        FLOOR_SOCKET,
                        0.0,
                    ),
                    sockets,
                )
                .expect("equipment sits on the floor");
        }
        luma_scene::venue::resolve(&graph, sockets)
    }

    fn geometry(venue: ResolvedVenue) -> VenueGeometry {
        VenueGeometry {
            fixtures: Vec::new(),
            venue,
            definitions: HashMap::new(),
            environment: VenueEnvironment::default(),
            haze: VenueHaze::default(),
            lasers: Default::default(),
            venue_id: "venue".into(),
            models: BTreeMap::new(),
        }
    }

    #[test]
    fn booth_prefers_decks_over_the_mixer() {
        let geometry = geometry(venue(&[
            ("m", "stage_lab/mixer_djm_a9.glb", [1.0, 0.0, 0.0]),
            ("d", "stage_lab/cdj_3000x.glb", [2.0, 3.0, 1.0]),
        ]));
        // Data space (x, y, z) into world space is (x, -y, z). The pose is the
        // piece's *origin*, and a GLB's pivot is wherever the modeller left it
        // — a decimetre or so off its mount socket — so this asserts which
        // piece won, not a pose the catalog does not promise.
        let booth = geometry.booth().expect("a cdj is a booth");
        assert!(booth.distance(Vec3::new(2.0, -3.0, 1.0)) < 0.5, "{booth:?}");
    }

    #[test]
    fn booth_finds_a_whole_dj_booth() {
        let geometry = geometry(venue(&[
            ("d", "stage_lab/cdj_3000x.glb", [2.0, 3.0, 1.0]),
            ("b", "assembly/dj_booth", [-4.0, 1.0, 0.0]),
        ]));
        let booth = geometry.booth().expect("a dj booth is a booth");
        assert!(
            booth.distance(Vec3::new(-4.0, -1.0, 0.0)) < 0.5,
            "{booth:?}"
        );
    }

    #[test]
    fn booth_is_none_without_decks_or_a_mixer() {
        let geometry = geometry(venue(&[(
            "s",
            "stage_lab/speaker_dbr15.glb",
            [0.0, 0.0, 0.0],
        )]));
        assert_eq!(geometry.booth(), None);
    }

    #[test]
    fn an_empty_venue_has_no_pieces() {
        let geometry = geometry(venue(&[]));
        assert!(geometry.is_empty());
        assert!(geometry.pieces().is_empty());
    }

    /// Light is linear Rec. 2020; the renderer draws linear sRGB. An sRGB
    /// red is the renderer's red at the same light, and a red deeper than
    /// sRGB is the nearest red it has, never a negative channel.
    #[test]
    fn head_color_reaches_the_renderer_in_srgb() {
        let head = |color: [f64; 3], dimmer: f32| {
            let state = UniverseState {
                primitives: [(
                    "par".to_string(),
                    PrimitiveState {
                        dimmer,
                        color: color.map(|v| v as f32),
                        strobe: 0.0,
                        position: [0.0, 0.0],
                        speed: 1.0,
                        aim: None,
                    },
                )]
                .into(),
                lasers: Vec::new(),
            };
            asked(Some(&state), "par", 0).unwrap()
        };
        let red = luma_patterns::color_space::from_srgb([1., 0., 0.]);
        let peak = red.iter().copied().fold(0., f64::max);
        let drawn = head(red.map(|v| v / peak), (0.5 * peak) as f32);
        assert!((drawn.dimmer - 0.5).abs() < 1e-5);
        assert!(drawn.color[0] == 1.0 && drawn.color[1].max(drawn.color[2]) < 1e-5);
        // A stored clip's color, converted by primaries only, draws as the
        // renderer drew its old numbers.
        let orange = luma_patterns::color_space::from_linear_srgb([1., 0.5, 0.]);
        let peak = orange.iter().copied().fold(0., f64::max);
        let drawn = head(orange.map(|v| v / peak), (0.5 * peak) as f32);
        assert!((drawn.dimmer - 0.5).abs() < 1e-5);
        assert!((drawn.color[0] - 1.0).abs() < 1e-5 && (drawn.color[1] - 0.5).abs() < 1e-5);
        let deep = head([1., 0., 0.], 0.5);
        assert!(deep.color.iter().all(|v| (0.0..=1.0).contains(v)) && deep.color[0] == 1.0);
        assert!(deep.dimmer > 0.5 && deep.dimmer <= 1.0);
    }

    /// The stage draws a library fixture's light, not its request: the
    /// HYT's white strip asked for red stays dark, as it does on the rig,
    /// and its RGB cells asked for white are white.
    #[test]
    fn the_stage_draws_a_library_fixtures_light_not_its_request() {
        let root = crate::resources::source_resources_root().expect("the shipped bundle");
        let path = crate::fixtures::library::fixture_path("oppsk/hyt-006-384sl");
        let def = crate::fixtures::definition(&root, &path).unwrap();
        let fixture = PatchedFixture {
            mode_name: "64ch".into(),
            fixture_path: path.clone(),
            num_channels: 64,
            ..patched("hyt")
        };
        let lights = StageLights::new(&[fixture], &HashMap::from([(path, (*def).clone())]));
        let ask = |color: [f32; 3]| PrimitiveState {
            dimmer: 1.0,
            color,
            strobe: 0.0,
            position: [0.0, 0.0],
            speed: 0.0,
            aim: None,
        };
        let red = luma_patterns::color_space::from_linear_srgb([1.0, 0.0, 0.0]).map(|v| v as f32);
        let state = UniverseState {
            primitives: (0..48)
                .map(|c| {
                    (
                        format!("hyt:{c}"),
                        ask(if c % 3 == 2 { red } else { [1.0; 3] }),
                    )
                })
                .collect(),
            lasers: Vec::new(),
        };
        let still = Slice {
            open: 0.0,
            length: 0.0,
        };
        let frame = lights.frame(Some(&state), still);
        let white_strip = frame.primitive("hyt", 2).unwrap();
        assert!(white_strip.dimmer < 1e-4, "{white_strip:?}");
        let rgb = frame.primitive("hyt", 0).unwrap();
        assert!(
            rgb.dimmer > 0.99 && rgb.color.iter().all(|&v| v > 0.99),
            "{rgb:?}"
        );
    }

    #[test]
    fn head_state_falls_back_to_the_bare_fixture_id() {
        let mut state = UniverseState::default();
        state.primitives.insert(
            "par".into(),
            PrimitiveState {
                dimmer: 0.5,
                color: [1.0, 1.0, 1.0],
                strobe: 0.0,
                position: [0.0, 0.0],
                speed: 1.0,
                aim: None,
            },
        );
        assert_eq!(asked(Some(&state), "par", 0).map(|p| p.dimmer), Some(0.5));
        assert!(asked(Some(&state), "other", 0).is_none());
        assert!(asked(None, "par", 0).is_none());
    }

    #[test]
    fn a_venue_with_no_projectors_draws_no_lasers() {
        assert!(laser_scans(&LaserRig::default(), &UniverseState::default(), None, 0.).is_empty());
    }

    #[test]
    fn a_scan_is_posed_in_world_space() {
        let rig = LaserRig {
            projectors: vec![Projector {
                id: "p".into(),
                basis: Basis {
                    origin: DVec3::new(2., 3., 1.),
                    forward: DVec3::NEG_Y,
                    right: DVec3::X,
                    up: DVec3::Z,
                },
                settings: Settings::default(),
                own: false,
                limit: None,
                window_m: [0.1, 0.04],
            }],
            window: None,
            shared: Settings::default(),
        };
        let state = UniverseState {
            lasers: vec![Layer {
                projector: "p".into(),
                layer: 0,
                draw: Draw::Beams,
                points: vec![Point {
                    at: [0., 0.],
                    rgb: [1.; 3],
                }],
                intensity: 1.,
            }],
            ..Default::default()
        };
        let scans = laser_scans(&rig, &state, None, 0.);
        let [scan] = scans.as_slice() else {
            panic!("one projector, one scan: {scans:?}");
        };
        assert!(
            (scan.origin - Vec3::new(2., -3., 1.)).length() < 1e-5,
            "{scan:?}"
        );
        let lit = scan
            .points
            .iter()
            .find(|p| p.rgb != [0.; 3])
            .expect("a lit point");
        let elevation = 15_f32.to_radians();
        let toward = Vec3::new(0., elevation.cos(), elevation.sin());
        let direction = scan.direction(lit.x, lit.y);
        assert!(
            (direction - toward).length() < 1e-3,
            "{direction} vs {toward}"
        );
    }
}
