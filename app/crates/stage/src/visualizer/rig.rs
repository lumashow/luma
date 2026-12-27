use super::*;

/// The builder's catalog: the same supply the backend solves with, fixture
/// bundle included. A builder that could not measure a housing would preview
/// every light half-buried in the truss it is being dropped on.
fn load_sockets() -> Option<luma_scene::catalog::VenueSockets> {
    let resources_root = luma_lib::resources::resources_root().ok();
    luma_scene::catalog::VenueSockets::load(
        luma_lib::resources::meshes_root(resources_root.as_deref()),
        std::sync::Arc::new(luma_lib::venue_graph::BundledFixtures(
            resources_root.unwrap_or_default(),
        )),
    )
    .ok()
}

impl Visualizer {
    /// `subject` is the score that should light the rig, when the view was
    /// opened over a track editor. Compositing it is a dispatch command like
    /// any other; what is *not* a command is the per-frame sample that follows
    /// — see [`Library::sample_universe`].
    pub(crate) fn open(s: &mut Luma, venue_id: &str, subject: Option<Lit>) -> Self {
        let library = &s.library;
        let rig = library.venue_rig(venue_id);
        // The three local, device-global view settings — grid, gizmos and the
        // render percent. Read here rather than per venue because that is what
        // device-global means: they are the operator's answer, and the room the
        // view happens to open on is not asked.
        let settings = library.settings();
        // The venue's own environment arrives with its rig; until then the
        // default room, which is the picture this app has always opened with.
        let (unsettled, unsettled_haze) = crate::area(s).saves.unsettled_room(venue_id);
        let environment = unsettled.unwrap_or_default();
        let composite = subject
            .clone()
            .map(|lit| (library.composite_score(&lit.score), lit));
        let venue = venue_id.to_string();
        // The builder's catalog reads every mesh it measures from disk, so it
        // loads off the UI thread while the rig does.
        let sockets = library.tokio().spawn_blocking(load_sockets);
        let load = async move {
            // The composite first: it is what makes the sample non-empty, and
            // a rig that appeared before its light would flash dark.
            let mut installed = None;
            if let Some((composite, lit)) = composite {
                if composite.await.is_ok() {
                    installed = Some(lit);
                }
            }
            let loaded = rig.await;
            let sockets = sockets.await.ok().flatten();
            // Defaulted rather than surfaced: a settings read that failed still
            // has to leave a drawable viewport, and `AppSettings::default` is
            // exactly the chrome this app has always opened with.
            let settings = settings.await.unwrap_or_default();
            (installed, loaded, sockets, settings)
        };
        s.spawn(load, move |s, (installed, loaded, sockets, settings), _| {
            // Addressed to the room, not merely to whatever stage is up: a
            // rig landing after the eye moved to another venue must not
            // paint into the stage that replaced it.
            let Some(state) = crate::visualizer_mut(s).filter(|it| it.venue_id == venue) else {
                return;
            };
            state.composite_landed(installed);
            // First: the lens decides how far back the view of the rig is.
            state.render_controls.apply_settings(&settings);
            let wanted = if state.rig_generation == 0 {
                state.rig_loaded(loaded, sockets)
            } else {
                Default::default()
            };
            let warm = state.warm_assets();
            load_models(s, venue.clone(), wanted);
            let Some(warm) = warm else {
                return;
            };
            let warmed = s.library.tokio().spawn_blocking(warm);
            s.spawn(warmed, move |s, warmed, _| {
                let Ok(warmed) = warmed else { return };
                let Some(state) = crate::visualizer_mut(s).filter(|it| it.venue_id == venue) else {
                    return;
                };
                let mut stage = state.stage.borrow_mut();
                if matches!(stage.assets, Some(Warming::Loading)) {
                    stage.assets = Some(Warming::Ready(warmed));
                }
            });
        });
        let named = venue_id.to_string();
        s.spawn(s.library.venues(), move |s, venues, _| {
            let name = venues
                .ok()
                .and_then(|venues| venues.into_iter().find(|v| v.id == named))
                .map(|v| v.name);
            if let (Some(name), Some(state)) = (
                name,
                crate::visualizer_mut(s).filter(|it| it.venue_id == named),
            ) {
                state.venue_name = name;
            }
        });
        let mut render_controls = RenderControls::new(environment);
        if let Some(haze) = unsettled_haze {
            render_controls.haze = haze;
        }

        Self {
            venue_id: venue_id.to_string(),
            // Until the library names it, the id stands in for the name.
            venue_name: venue_id.to_string(),
            models: BTreeMap::new(),
            model_batch: Arc::new(()),
            told_lost: Vec::new(),
            subject,
            lit: None,
            bass: None,
            song: Default::default(),
            motors: Default::default(),
            gpu_enabled: stage_gpu_enabled(),
            status: Status::Loading,
            camera: opening_camera(
                &Framing::default(),
                &Viewfinder::new(FOV_Y_DEG, DEFAULT_ASPECT),
            ),
            framing: Framing::default(),
            owes_opening_pose: false,
            saved_pose: None,
            posed: false,
            drag: None,
            fly: None,
            tour: None,
            pointer_locked: false,
            fly_speed: 1.0,
            pivot_dot: None,
            editor_drag: None,
            selection: Selection::default(),
            gizmo_mode: GizmoMode::Translate,
            gizmo_hover: None,
            size: Vec2::ZERO,
            viewport_origin: Vec2::ZERO,
            device: None,
            venue_environment: environment,
            render_controls,
            settings: Default::default(),
            settings_page: Default::default(),
            view_menu_open: false,
            section: None,
            presentation: false,
            bottom_bar_visible: false,
            environment_edited: unsettled.is_some(),
            haze_edited: unsettled_haze.is_some(),
            fps_panel: Popover::default(),
            exporting: false,
            build: None,
            rig_generation: 0,
            rigging: false,
            work_light: luma_scene::environment::WORK_LIGHT,
            stage: Rc::default(),
        }
    }

    pub(crate) fn gpu_enabled(&self) -> bool {
        self.gpu_enabled
    }

    pub(crate) fn venue_environment(&self) -> VenueEnvironment {
        self.venue_environment
    }

    /// The render controls are re-derived from it, which is what puts the new light on
    /// screen: its `house` field rides in the idle key, so a resting viewport
    /// wakes for the change rather than re-presenting the room it had.
    pub(crate) fn set_venue_environment(&mut self, environment: VenueEnvironment) {
        self.venue_environment = environment;
        self.render_controls.set_environment(self.environment());
    }

    /// Previewing a score uses the saved room: selecting one changes its
    /// fixtures' output, not the time of day or the house lights. Rigging uses
    /// the same room under a work light of its own, which is never saved, until
    /// the venue's own light is what is being set ([`Self::work_lit`]), and
    /// the camera walkthrough keeps a dark room lit enough to look around — see
    /// [`Self::tour_lit`].
    pub(crate) fn environment(&self) -> VenueEnvironment {
        if self.work_lit() {
            self.venue_environment.lit_at(self.work_light)
        } else {
            self.tour_lit(self.venue_environment)
        }
    }

    /// Whether the room is seen under the work light. Setting the venue's own
    /// light shows that light instead: a dial that changes nothing on screen
    /// reads as broken.
    pub(crate) fn work_lit(&self) -> bool {
        self.rigging && self.section != Some(Section::Light)
    }

    /// The crowd is being worked on: its areas are drawn on the floor, and a
    /// click on one takes it before anything standing in front of it.
    pub(crate) fn crowd_open(&self) -> bool {
        self.rigging && self.section == Some(Section::Crowd)
    }

    pub(crate) fn open_section(&mut self, section: Section) {
        self.section = Some(section);
        self.render_controls.set_environment(self.environment());
    }

    /// Open `section`, or shut it when it is the open one. An area is edited in
    /// the crowd's section, so leaving that lets go of the area.
    pub(crate) fn toggle_section(&mut self, section: Section) {
        let open = self.section.is_some_and(|open| open.same(section));
        self.section = (!open).then_some(section);
        if !self.crowd_open()
            && let Some(build) = self.build.as_mut().filter(|b| b.selected_area().is_some())
        {
            build.select(None);
        }
        self.render_controls.set_environment(self.environment());
    }

    /// Work on one area of the crowd, or with `None` on all of it.
    pub(crate) fn choose_area(&mut self, area: Option<String>) {
        self.selection.clear();
        if let Some(build) = self.build.as_mut() {
            build.select(area);
        }
    }

    pub(super) fn set_rigging(&mut self, rigging: bool) {
        self.rigging = rigging;
        self.set_work_light(luma_scene::environment::WORK_LIGHT);
    }

    pub(crate) fn set_work_light(&mut self, fraction: f32) {
        self.work_light = fraction;
        self.render_controls.set_environment(self.environment());
    }

    /// Moving between scores inside one room changes only *what is composited*
    /// — the rig, the camera framing and the GPU are all still about the same
    /// venue. Tearing the stage down to re-light it would drop the device and
    /// re-frame the camera, so a glance between two documents would restart the
    /// view. Compositing is a dispatch command like any other; the per-frame
    /// sample that follows is not (see [`Library::sample_universe`]).
    pub(super) fn relight(s: &mut Luma, subject: Option<Lit>) {
        let Some(state) = crate::visualizer_mut(s) else {
            return;
        };
        let left = std::mem::replace(&mut state.subject, subject.clone());
        state.render_controls.set_environment(state.environment());
        let Some(lit) = subject else {
            // Nothing on screen is about a score any more, so the rig goes
            // dark, on the stage and on the wire: the engine samples what it
            // holds for both.
            state.lit = None;
            if let Some(left) = left {
                s.spawn_if(s.library.leave_score(&left.score), |_, _, _| false);
            }
            return;
        };
        let composite = s.library.composite_score(&lit.score);
        s.spawn(composite, move |s, composited, _| {
            let landed = composited.is_ok().then_some(lit);
            if let Some(state) = crate::visualizer_mut(s) {
                state.composite_landed(landed);
            }
        });
    }

    /// Two composites can be outstanding at once — a fast one issued after a
    /// slow one — and the later *answer* is not necessarily the later *ask*.
    /// Checking against the current subject is what keeps the readout from
    /// naming a score the stage has already left.
    fn composite_landed(&mut self, landed: Option<Lit>) {
        if landed.is_some() && landed != self.subject {
            return;
        }
        if let Some(landed) = landed {
            self.lit = Some(landed);
        }
    }

    fn warm_assets(&mut self) -> Option<impl FnOnce() -> assets::Library + Send + use<>> {
        let mut stage = self.stage.borrow_mut();
        if !self.gpu_enabled || stage.gpu.is_some() || stage.assets.is_some() {
            return None;
        }
        let scene = stage.scene.clone()?;
        let definitions = stage.definitions.clone();
        stage.assets = Some(Warming::Loading);
        Some(move || {
            let mut assets = assets::Library::new(luma_lib::resources::meshes_root(None));
            // A frame that fails here fails the same way on the stage, which
            // says so; this one only loads.
            let _ = luma_render::build_frame(&scene, &definitions, 0.0, &mut assets);
            assets
        })
    }

    /// An edit shows as it is made, ahead of the write and the reload that
    /// follows it.
    pub(crate) fn set_lasers(&mut self, rig: luma_lib::laser::LaserRig) {
        let mut stage = self.stage.borrow_mut();
        stage.lasers = rig;
        stage.idle = None;
    }

    pub(crate) fn set_laser_test(&mut self, projector: Option<String>) {
        let mut stage = self.stage.borrow_mut();
        stage.laser_test = projector;
        stage.idle = None;
    }

    /// Returns the models to ask [`load_models`] for.
    pub(crate) fn rig_reloaded(&mut self, loaded: Result<Rig, LibraryError>) -> BTreeSet<FileHash> {
        if matches!(self.status, Status::Loading) {
            return self.rig_loaded(loaded, None);
        }
        let camera = self.camera;
        let wanted = self.rig_loaded(loaded, None);
        self.camera = camera;
        self.owes_opening_pose = false;
        wanted
    }

    pub(super) fn opening_pose(&self) -> Camera {
        let camera = opening_camera(&self.framing, &self.view_finder());
        match self.saved_pose {
            Some(pose) => pose.applied(camera),
            None => camera,
        }
    }

    pub(crate) fn settled_pose(&self) -> Option<Pose> {
        self.posed.then(|| Pose::of(&self.camera))
    }

    pub(crate) fn restore_pose(&mut self, pose: Option<Pose>) {
        self.saved_pose = pose;
    }

    fn rig_loaded(
        &mut self,
        loaded: Result<Rig, LibraryError>,
        sockets: Option<luma_scene::catalog::VenueSockets>,
    ) -> BTreeSet<FileHash> {
        let rig = match loaded {
            Ok(rig) => rig,
            Err(error) => {
                log::warn!("could not load the rig: {error}");
                self.status = Status::Empty("Could not load the rig".to_string());
                return BTreeSet::new();
            }
        };
        // The builder first, and whether or not there is anything to draw: an
        // empty room is exactly the room a builder is for, and a page that
        // waited for a piece before offering a palette could never place the
        // first one.
        match self.build.as_mut() {
            Some(build) => build.adopt(&rig),
            None => {
                self.build = sockets
                    .or_else(load_sockets)
                    .and_then(|sockets| crate::stage::Build::new(&self.venue_id, &rig, sockets));
            }
        }
        // No early return for an empty rig. A venue with nothing in it is
        // exactly the venue the builder exists to fill, and returning here left
        // it with no scene — so no floor, no grid, and nothing to put a first
        // piece *on*. The room is built whether or not anything is patched;
        // an empty rig is no reason to draw an empty pane.
        let definitions: BTreeMap<_, _> = rig
            .definitions
            .iter()
            .map(|(path, def)| (path.clone(), luma_scene::definition::Definition::from(def)))
            .collect();
        if !self.environment_edited {
            self.venue_environment = rig.environment;
        }
        // Its own guard, not the environment's: a density scrub in flight is a
        // local edit the rig read knows nothing about, and adopting the stored
        // row over it would snap the slider back under the hand.
        if !self.haze_edited {
            self.render_controls.haze = rig.haze;
        }
        self.render_controls.set_environment(self.environment());
        let graph = rig.rows.to_graph();
        let room = graph
            .as_ref()
            .and_then(|graph| graph.node(graph.root()))
            .map(|root| &root.params);
        self.render_controls.room = room
            .and_then(luma_scene::venue::room_size)
            .map(|size| size.map(|m| m as f32));
        self.render_controls.wall_shade =
            room.map_or(luma_scene::venue::WALL_SHADE, luma_scene::venue::wall_shade);
        let mut scene = scene(
            &rig,
            &definitions,
            self.environment(),
            self.render_controls.haze,
        );
        let wanted = self.want_models(&scene);
        draw_models(&mut scene, &self.models);
        self.framing = scene.framing(&definitions);
        self.camera = self.opening_pose();
        self.owes_opening_pose = true;
        // A selection names authored objects; a reloaded scene may no longer
        // have some of them. Dropping the dead names here is what makes a
        // deleted piece *deselected* rather than a slot for the next pick to
        // misresolve.
        self.selection.retain(|object| match object {
            EditorObject::Fixture(id) => scene.fixtures.iter().any(|f| f.id.as_str() == id),
            EditorObject::StagePiece(id) => scene.pieces.iter().any(|p| p.id.as_str() == id),
        });
        let mut stage = self.stage.borrow_mut();
        stage.definitions = definitions;
        stage.lights = luma_lib::stage_render::StageLights::new(&rig.fixtures, &rig.definitions);
        stage.strobes = FixtureStrobes::new(&rig);
        stage.lasers = rig.lasers.clone();
        stage.scene = Some(scene);
        let build = self.build.as_ref();
        stage
            .crowd
            .moved(build.map(crate::stage::Build::audience).unwrap_or_default());
        // A new scene is a frame owed. The idle gate's key deliberately does
        // not carry scene contents, so a resting viewport handed a reloaded
        // rig would keep re-presenting the room it had — a deleted piece
        // stayed on screen until a click or the camera changed the key.
        stage.idle = None;
        drop(stage);
        self.status = Status::Live;
        wanted
    }

    /// All the models share one decode budget. Replace the batch when the
    /// set changes, and keep it across pose edits.
    fn want_models(&mut self, scene: &scene_desc::Scene) -> BTreeSet<FileHash> {
        let wanted: BTreeSet<FileHash> = scene
            .pieces
            .iter()
            .filter_map(|piece| match &piece.geometry {
                scene_desc::Geometry::Model(model) => Some(model.file.clone()),
                _ => None,
            })
            .collect();
        if self.models.keys().eq(&wanted) {
            return BTreeSet::new();
        }
        self.model_batch = Arc::new(());
        // Keep existing pieces visible while the replacement batch loads.
        self.models = wanted
            .iter()
            .map(|key| (key.clone(), self.models.remove(key).flatten()))
            .collect();
        wanted
    }

    /// Whether to tell the person that this batch lost geometry.
    fn models_landed(&mut self, batch: &Arc<()>, landed: VenueModels, lost: bool) -> bool {
        if !Arc::ptr_eq(batch, &self.model_batch) {
            return false;
        }
        // A batch that lost a download is asked for again after the next edit.
        let tell = lost && !self.models.keys().eq(&self.told_lost);
        if tell {
            self.told_lost = self.models.keys().cloned().collect();
        }
        self.models = landed;
        // A view nobody has moved is fitted again to what is now in the room.
        let untouched = !self.dragging_pose() && self.camera == self.opening_pose();
        let mut stage = self.stage.borrow_mut();
        let stage = &mut *stage;
        let Some(scene) = stage.scene.as_mut() else {
            return tell;
        };
        draw_models(scene, &self.models);
        self.framing = scene.framing(&stage.definitions);
        stage.idle = None;
        if untouched {
            self.camera = self.opening_pose();
        }
        tell
    }

    /// Whatever the renderer made on its last device is gone, and so is what
    /// it had to say of it. The next prepaint starts over.
    pub(crate) fn gpu_lost(&mut self) {
        let mut stage = self.stage.borrow_mut();
        stage.gpu = None;
        stage.previous = None;
        stage.displayed_pick = None;
        stage.idle = None;
        stage.resting = false;
        stage.error = None;
    }

    /// GPU acquisition itself happens on that worker. A failure is returned as
    /// an asynchronous frame result, so opening the screen never blocks the UI.
    pub(super) fn gpu_ready(&mut self) -> bool {
        if !self.gpu_enabled {
            return false;
        }
        if self.stage.borrow().gpu.is_some() {
            return true;
        }
        let mut stage = self.stage.borrow_mut();
        let assets = match stage.assets.take() {
            Some(Warming::Ready(assets)) => assets,
            _ => assets::Library::new(luma_lib::resources::meshes_root(None)),
        };
        stage.gpu = Some(Gpu {
            viewport: AsyncViewport::new(),
            work: StageWork::default(),
            submission: Submission::default(),
            assets,
            picks: PickTimeline::default(),
            pick_cache: PickCache::default(),
            pace: super::gpu::Pace::default(),
            counted: 0,
            exported: None,
            hdr: false,
        });
        true
    }
}

/// Read the models [`Visualizer::want_models`] named, off the UI thread, and
/// draw them when they land: the rig is on screen meanwhile.
pub(crate) fn load_models(s: &mut Luma, venue: String, wanted: BTreeSet<FileHash>) {
    if wanted.is_empty() {
        return;
    }
    let Some(state) = crate::visualizer_mut(s) else {
        return;
    };
    let batch = state.model_batch.clone();
    let pending = s.library.venue_models(&venue, wanted);
    s.spawn(pending, move |s, landed, _| {
        let (models, lost) = landed.unwrap_or_else(|error| {
            log::warn!("could not load the models: {error}");
            (VenueModels::new(), true)
        });
        let tell =
            crate::visualizer_mut(s).is_some_and(|state| state.models_landed(&batch, models, lost));
        if tell {
            s.report("Some 3D models could not be drawn");
        }
    });
}

fn draw_models(scene: &mut scene_desc::Scene, models: &VenueModels) {
    for piece in &mut scene.pieces {
        if let scene_desc::Geometry::Model(model) = &mut piece.geometry {
            model.load(models.get(&model.file).cloned().flatten());
        }
    }
}

/// The state map is **empty**: head state arrives per frame through
/// [`luma_render::StateSource`] instead.
///
/// Every pose here is read off the solved graph, through the same
/// [`stage_render::piece_of`] the offscreen path uses: the two differ in
/// render settings, never in where anything is.
pub fn scene(
    rig: &Rig,
    definitions: &BTreeMap<String, luma_scene::definition::Definition>,
    environment: VenueEnvironment,
    haze: luma_scene::environment::VenueHaze,
) -> scene_desc::Scene {
    // A fixture node's id *is* its `fixtures` row id, which is what makes the
    // patch and the placement two halves of one fixture without either half
    // storing the other's key.
    let placed: HashMap<&str, &_> = rig
        .venue
        .nodes
        .iter()
        .filter(|node| !node.drawn_as_piece)
        .map(|node| (node.id.as_str(), node))
        .collect();
    scene_desc::Scene {
        id: "live".into(),
        times: Vec::new(),
        camera: scene_desc::CameraPose {
            position: [0.0; 3],
            target: [0.0; 3],
        },
        editing: true,
        aim_arrows: false,
        // The one preset a venue is drawn under, with the haze resolution
        // reduced for the live path. The render controls overwrite the fill dials each
        // frame; the house, the sky and the haze are re-read from this
        // environment and this haze there too, so the lamps hang and the room
        // has its atmosphere from the first frame on.
        render: scene_desc::RenderSettings::room(
            environment,
            haze,
            FOV_Y_DEG,
            luma_render::LIVE_HAZE_RESOLUTION,
        ),
        selected_fixture_ids: Vec::new(),
        editor: scene_desc::Editor::default(),
        // A fixture whose definition did not resolve has no mesh and no cone,
        // and one nobody has placed has nowhere to be, so both are left out
        // rather than drawn as a guess at the origin.
        fixtures: rig
            .fixtures
            .iter()
            .filter(|f| definitions.contains_key(&f.fixture_path))
            .filter_map(|f| {
                let node = placed.get(f.id.as_str())?;
                Some(scene_desc::Fixture {
                    id: f.id.clone(),
                    fixture_path: f.fixture_path.clone(),
                    mode_name: f.mode_name.clone(),
                    pos: node.position.map(|v| v as f32),
                    rot: node.rotation.map(|v| v as f32),
                    aim: luma_scene::venue::ANGLE_PARAMS
                        .map(|key| node.params.get(key).copied().unwrap_or(0.0) as f32),
                })
            })
            .collect(),
        pieces: rig
            .venue
            .nodes
            .iter()
            .filter_map(stage_render::piece_of)
            .collect(),
        state: BTreeMap::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::visualizer::test_support::{empty_pick, empty_rig, visualizer};

    #[test]
    fn a_reloaded_rig_keeps_the_view_and_is_what_framing_shows() {
        let camera = Camera::default();
        let mut state = visualizer(None, empty_pick(camera));
        state.status = Status::Live;
        let gone = luma_scene::aabb::Aabb::new(Vec3::splat(-50.), Vec3::splat(50.));
        state.framing = Framing::of([], [gone]);
        state.rig_reloaded(Ok(empty_rig()));
        assert_eq!(state.camera, camera);
        assert_eq!(state.framing.bounds(), Framing::of([], []).bounds());
    }

    #[test]
    fn a_venue_model_is_read_once_and_kept_across_reloads() {
        let model = FileHash::of(b"deck");
        let rig = || {
            let mut rig = empty_rig();
            rig.venue
                .nodes
                .push(luma_lib::models::venue_graph::ResolvedNode {
                    id: "set".into(),
                    kind: "piece".into(),
                    catalog_ref: Some(format!("glb:{model}")),
                    label: None,
                    parent_id: Some("venue".into()),
                    position: [0.0; 3],
                    rotation: [0.0; 3],
                    facing: [0.0, 0.0, -1.0],
                    array_index: None,
                    drawn_as_piece: true,
                    params: Default::default(),
                });
            rig
        };
        let wanted = BTreeSet::from([model.clone()]);
        let mut state = visualizer(None, empty_pick(Camera::default()));
        state.status = Status::Live;
        assert_eq!(state.rig_reloaded(Ok(rig())), wanted);
        assert!(
            state.rig_reloaded(Ok(rig())).is_empty(),
            "already being read"
        );

        let first = state.model_batch.clone();
        state.rig_reloaded(Ok(empty_rig()));
        assert_eq!(state.rig_reloaded(Ok(rig())), wanted);
        assert!(
            !state.models_landed(&first, BTreeMap::new(), true),
            "an older failure cannot replace a new load of the same model"
        );
        assert!(state.rig_reloaded(Ok(rig())).is_empty(), "still loading");
        assert!(state.models_landed(&state.model_batch.clone(), BTreeMap::new(), true));
        assert_eq!(
            state.rig_reloaded(Ok(rig())),
            wanted,
            "one not had is retried"
        );
        assert!(
            !state.models_landed(&state.model_batch.clone(), BTreeMap::new(), true),
            "the retry is not told of again"
        );
        assert_eq!(state.rig_reloaded(Ok(rig())), wanted);

        let deck = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../resources/meshes/stage_lab/stage_praticavel_2x1x1.glb");
        let deck = Arc::new(luma_scene::mesh::load(&deck).unwrap());
        let stand_in = state.framing.bounds();
        state.models_landed(
            &state.model_batch.clone(),
            BTreeMap::from([(model.clone(), Some(deck))]),
            false,
        );
        let framed = state.framing.bounds();
        assert_ne!(framed, stand_in, "framed by the model's own box");

        assert!(state.rig_reloaded(Ok(rig())).is_empty());
        assert_eq!(state.framing.bounds(), framed);

        let mut more = rig();
        let mut extra = more.venue.nodes.last().unwrap().clone();
        extra.id = "another".into();
        extra.catalog_ref = Some(format!("glb:{}", FileHash::of(b"another")));
        more.venue.nodes.push(extra);
        assert_eq!(state.rig_reloaded(Ok(more)).len(), 2);
        {
            let stage = state.stage.borrow();
            let scene = stage.scene.as_ref().unwrap();
            assert!(
                scene.pieces.iter().any(|piece| matches!(&piece.geometry,
                    scene_desc::Geometry::Model(m) if m.file == model && m.bounds().is_some()
                )),
                "the first model stays visible while the next loads"
            );
        }

        state.rig_reloaded(Ok(empty_rig()));
        assert_eq!(
            state.rig_reloaded(Ok(rig())),
            wanted,
            "removed models are released"
        );

        assert!(
            !state.models_landed(&first, BTreeMap::new(), true),
            "a superseded batch is nobody's news"
        );
        state.models_landed(
            &state.model_batch.clone(),
            BTreeMap::from([(model.clone(), None)]),
            true,
        );
        assert!(
            state.rig_reloaded(Ok(rig())).is_empty(),
            "a refused mesh is settled"
        );
    }
}
