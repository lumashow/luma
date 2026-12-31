use super::*;

/// Separated from [`PickSnapshot`] because it is the expensive half and the
/// half that almost never changes. A playing score moves colour through a
/// static rig: the same meshes at the same transforms, frame after frame.
/// Rebuilding this per frame cost more than the whole rest of the UI thread's
/// share of a frame, so it is built once and shared by every snapshot whose
/// draw list still matches its [`PickTopology`] and [`Self::models`].
#[derive(Default)]
pub(super) struct PickGeometry {
    pub(super) topology: Arc<PickTopology>,
    pub(super) graph: SceneGraph,
    pub(super) anchors: HashMap<EditorObject, Vec3>,
    /// Geometry bounds in camera world space, including every draw of an object.
    pub(super) bounds: HashMap<EditorObject, Aabb>,
    /// Each picked draw's transform, in order. With the topology, every input
    /// the build reads from the frame, so an equal list is the same geometry.
    models: Vec<Mat4>,
}

/// What the picked draws draw, apart from where: their meshes and the
/// objects they belong to. Moving heads turn on every frame of a playing
/// score and change none of this, so the hit test posed again for them
/// keeps it.
#[derive(Default)]
pub(super) struct PickTopology {
    /// The frame's meshes by index, where a picked draw draws one.
    pub(super) meshes: Vec<Option<Arc<TriMesh>>>,
    /// The object of each picked draw, which is the scene graph's node of the
    /// same index. Identity is the *authored id*, never the node index: an
    /// index names whatever inherited the slot after a re-solve, so a
    /// selection held by index could point at some other object.
    pub(super) objects: Vec<Option<EditorObject>>,
    /// Every object, in the order of its first draw.
    pub(super) ordered: Vec<EditorObject>,
    /// The meshes picked draws draw, by index and key: a mesh index means
    /// nothing on its own, and a re-banked frame can keep an index while
    /// changing what it points at. No other mesh is read, so cables rerouted
    /// around a moved piece keep this.
    mesh_keys: Vec<(usize, String)>,
    /// Each picked draw's mesh.
    draw_meshes: Vec<usize>,
}

/// The draws a hit test sees, with the object each names.
fn picked(
    frame: &luma_render::Frame,
) -> impl Iterator<Item = (&luma_render::frame::Draw, &EditorObject)> {
    picked_draws(frame).filter_map(|draw| Some((draw, draw.editor_object.as_ref()?)))
}

impl PickTopology {
    /// Whether `frame`'s picked draws draw these meshes for these objects, in
    /// this order. Compared in place rather than by building a fresh key:
    /// the whole point is to touch no allocator on the frames that match,
    /// which is nearly all of them.
    fn matches(&self, frame: &luma_render::Frame) -> bool {
        if !self.mesh_keys.iter().all(|(index, key)| {
            frame
                .meshes
                .get(*index)
                .is_some_and(|mesh| &mesh.key == key)
        }) {
            return false;
        }
        let mut resident = self.draw_meshes.iter().zip(&self.objects);
        for (draw, object) in picked(frame) {
            let Some((mesh, was)) = resident.next() else {
                return false;
            };
            if *mesh != draw.mesh || was.as_ref() != Some(object) {
                return false;
            }
        }
        resident.next().is_none()
    }

    fn of(frame: &luma_render::Frame, cache: &mut HashMap<String, Arc<TriMesh>>) -> Self {
        let mut meshes = vec![None; frame.meshes.len()];
        let mut mesh_keys = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut ordered = Vec::new();
        let mut objects = Vec::new();
        let mut draw_meshes = Vec::new();
        for (draw, object) in picked(frame) {
            if seen.insert(object) {
                ordered.push(object.clone());
            }
            objects.push(Some(object.clone()));
            draw_meshes.push(draw.mesh);
            if meshes[draw.mesh].is_none() {
                let mesh = &frame.meshes[draw.mesh];
                let picked = cache
                    .entry(mesh.key.clone())
                    .or_insert_with(|| Arc::new(hit_mesh(mesh)));
                meshes[draw.mesh] = Some(Arc::clone(picked));
                mesh_keys.push((draw.mesh, mesh.key.clone()));
            }
        }
        Self {
            meshes,
            objects,
            ordered,
            mesh_keys,
            draw_meshes,
        }
    }
}

/// What a ray tests for `mesh`.
fn hit_mesh(mesh: &luma_scene::mesh::MeshData) -> TriMesh {
    let drawn = TriMesh::new(
        mesh.vertices
            .iter()
            .map(|vertex| Vec3::from(vertex.position))
            .collect(),
        mesh.indices
            .chunks_exact(3)
            .map(|tri| [tri[0], tri[1], tri[2]])
            .collect(),
    );
    // A pointer aimed between a truss's tubes is still aimed at the truss.
    if luma_scene::truss::Truss::is_lattice(&mesh.key) {
        TriMesh::solid(drawn.bounds())
    } else {
        drawn
    }
}

impl PickGeometry {
    /// Whether `frame`'s picked draws stand where this geometry's did; its
    /// topology already matches.
    fn posed_as(&self, frame: &luma_render::Frame) -> bool {
        picked(frame)
            .map(|(draw, _)| draw.model)
            .eq(self.models.iter().copied())
    }
}

/// Transparent draws trail the opaque ones. Of them only a piece's glass is
/// an authored object, and it comes first ([`Transparent::Glass`]).
///
/// [`Transparent::Glass`]: luma_render::frame::Transparent::Glass
fn picked_draws(frame: &luma_render::Frame) -> impl Iterator<Item = &luma_render::frame::Draw> {
    let glass = frame
        .transparent
        .iter()
        .filter(|kind| **kind == luma_render::frame::Transparent::Glass)
        .count();
    let opaque = frame.draws.len().saturating_sub(frame.transparent.len());
    frame.draws.iter().take(opaque + glass)
}

/// It is immutable after submission and only becomes interactive when the
/// presentation carrying the same serial becomes the displayed image.
pub(super) struct PickSnapshot {
    pub(super) camera: Camera,
    pub(super) geometry: Arc<PickGeometry>,
    /// The pivot the frame drew its gizmo on, carried over from
    /// [`luma_render::Frame::gizmo_pivot`] so a press tests the widget that is
    /// actually on screen.
    pub(super) gizmo_pivot: Option<Vec3>,
    pub(super) gizmo_space: luma_scene::gizmo::GizmoSpace,
}

#[derive(Default)]
pub(super) struct PickCache {
    meshes: HashMap<String, Arc<TriMesh>>,
    geometry: Option<Arc<PickGeometry>>,
}

impl MeshSource for PickSnapshot {
    fn mesh(&self, handle: MeshHandle) -> Option<&TriMesh> {
        self.geometry
            .topology
            .meshes
            .get(handle.0 as usize)?
            .as_deref()
    }
}

impl PickSnapshot {
    pub(super) fn from_frame(
        frame: &luma_render::Frame,
        scene: &scene_desc::Scene,
        camera: Camera,
        cache: &mut PickCache,
    ) -> Self {
        profiling::scope!("from_frame");
        let geometry = match cache.geometry.take() {
            Some(resident) if resident.topology.matches(frame) => {
                if resident.posed_as(frame) {
                    resident
                } else {
                    let topology = Arc::clone(&resident.topology);
                    Arc::new(PickGeometry::pose(topology, frame, scene))
                }
            }
            _ => {
                let topology = Arc::new(PickTopology::of(frame, &mut cache.meshes));
                Arc::new(PickGeometry::pose(topology, frame, scene))
            }
        };
        cache.geometry = Some(Arc::clone(&geometry));
        Self {
            camera,
            geometry,
            gizmo_pivot: frame.gizmo_pivot,
            gizmo_space: scene.editor.gizmo_space,
        }
    }

    pub(super) fn ray(&self, at: Vec2, viewport: Vec2) -> luma_scene::Ray {
        self.camera.pixel_ray(at, viewport)
    }

    pub(super) fn pick(&self, at: Vec2, viewport: Vec2) -> Option<EditorObject> {
        self.geometry
            .graph
            .raycast(self.ray(at, viewport), Default::default(), self)
            .into_iter()
            .find_map(|hit| {
                self.geometry
                    .topology
                    .objects
                    .get(hit.node.0 as usize)?
                    .clone()
            })
    }

    pub(super) fn marquee(&self, marquee: Marquee, viewport: Vec2) -> Vec<EditorObject> {
        self.geometry
            .topology
            .ordered
            .iter()
            .filter(|object| {
                self.geometry
                    .anchors
                    .get(*object)
                    .is_some_and(|anchor| marquee.contains_world(&self.camera, viewport, *anchor))
            })
            .cloned()
            .collect()
    }
}

impl PickGeometry {
    /// `topology`'s draws, standing where `frame` puts them.
    fn pose(
        topology: Arc<PickTopology>,
        frame: &luma_render::Frame,
        scene: &scene_desc::Scene,
    ) -> Self {
        let mut graph = SceneGraph::new();
        let mut anchors = HashMap::with_capacity(topology.ordered.len());
        let mut bounds: HashMap<EditorObject, Aabb> =
            HashMap::with_capacity(topology.ordered.len());
        let mut models = Vec::with_capacity(topology.draw_meshes.len());
        for (draw, object) in picked(frame) {
            models.push(draw.model);
            let mesh_bounds = topology.meshes[draw.mesh]
                .as_ref()
                .map_or(Aabb::EMPTY, |mesh| mesh.bounds());
            if !mesh_bounds.is_empty() {
                let draw_bounds = Aabb::from_points(
                    mesh_bounds
                        .corners()
                        .map(|corner| draw.model.transform_point3(corner)),
                );
                match bounds.get_mut(object) {
                    Some(bounds) => bounds.union(&draw_bounds),
                    None => {
                        let mut object_bounds = Aabb::EMPTY;
                        object_bounds.union(&draw_bounds);
                        bounds.insert(object.clone(), object_bounds);
                    }
                }
            }
            graph.insert(
                None,
                draw.model,
                NodeContent::Mesh {
                    mesh: MeshHandle(draw.mesh as u32),
                    material: MaterialHandle(0),
                },
                NodeFlags::DEFAULT,
            );
            if !anchors.contains_key(object) {
                anchors.insert(
                    object.clone(),
                    object_pose(scene, object)
                        .map_or_else(|| draw.model.w_axis.truncate(), |pose| pose.anchor),
                );
            }
        }
        graph.update_world_transforms();
        Self {
            topology,
            graph,
            anchors,
            bounds,
            models,
        }
    }
}

pub(super) struct SerialPairing<T> {
    pending: BTreeMap<u64, T>,
}

impl<T> Default for SerialPairing<T> {
    fn default() -> Self {
        Self {
            pending: BTreeMap::new(),
        }
    }
}

impl<T> SerialPairing<T> {
    pub(super) fn submitted(&mut self, serial: u64, snapshot: T, outcome: SubmitOutcome) {
        if let SubmitOutcome::Replaced { dropped_serial } = outcome {
            self.pending.remove(&dropped_serial);
        }
        self.pending.insert(serial, snapshot);
    }

    pub(super) fn presented(&mut self, serial: u64) -> Option<T> {
        let snapshot = self.pending.remove(&serial);
        self.pending.retain(|candidate, _| *candidate > serial);
        snapshot
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pick_snapshots_follow_presented_serial_not_latest_submission() {
        let mut pairing = SerialPairing::default();
        pairing.submitted(1, "pixels-one", SubmitOutcome::Queued);
        pairing.submitted(2, "pixels-two", SubmitOutcome::Queued);
        pairing.submitted(
            3,
            "pixels-three",
            SubmitOutcome::Replaced { dropped_serial: 2 },
        );

        assert_eq!(pairing.presented(1), Some("pixels-one"));
        assert_eq!(pairing.presented(3), Some("pixels-three"));
        assert_eq!(pairing.presented(2), None);
    }

    #[test]
    fn presenting_newer_pixels_discards_stale_pick_worlds() {
        let mut pairing = SerialPairing::default();
        pairing.submitted(7, "old", SubmitOutcome::Queued);
        pairing.submitted(8, "displayed", SubmitOutcome::Queued);
        pairing.submitted(9, "future", SubmitOutcome::Queued);

        assert_eq!(pairing.presented(8), Some("displayed"));
        assert_eq!(pairing.presented(7), None);
        assert_eq!(pairing.presented(9), Some("future"));
    }

    #[test]
    fn picking_aims_with_the_stored_camera_not_the_shaken_one() {
        let camera = Camera {
            target: Vec3::new(1.0, -2.0, 3.0),
            ..Default::default()
        };
        let mut render = scene_desc::RenderSettings::dark_stage(50.0, 0.5);
        render.look.footage = scene_desc::Footage {
            enabled: true,
            handheld: 1.0,
            bass: 1.0,
            ..scene_desc::Footage::OFF
        };
        let scene = scene_desc::Scene {
            id: "shake".into(),
            times: vec![0.0],
            editing: true,
            aim_arrows: false,
            camera: scene_desc::CameraPose {
                position: coords::three_from_world(camera.position()).to_array(),
                target: coords::three_from_world(camera.target).to_array(),
            },
            render,
            selected_fixture_ids: Vec::new(),
            editor: Default::default(),
            fixtures: Vec::new(),
            state: std::collections::BTreeMap::new(),
            pieces: vec![scene_desc::Piece {
                id: "deck".into(),
                geometry: scene_desc::Geometry::mesh("stage_lab/stage_praticavel_2x1x1.glb"),
                kind: "floor".into(),
                pos: [1.0, 2.0, 3.0],
                rot: [0.0, 0.0, 0.6],
                scale: 1.0,
            }],
        };
        let mut library = assets::Library::new(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../resources/meshes"),
        );
        let viewport = Vec2::new(1200.0, 800.0);
        let object = EditorObject::StagePiece("deck".into());
        let mut still = None;
        for step in 0..8 {
            let moment = luma_render::Moment {
                bass: 1.0,
                ..luma_render::Moment::at(0.3 + f64::from(step) * 0.25)
            };
            let frame = build_frame_at(
                &scene,
                &Default::default(),
                &|_, _| None,
                moment,
                &mut library,
            )
            .unwrap();
            let shaken = (frame.camera.target - frame.camera.eye)
                .angle_between(camera.target - camera.position())
                .to_degrees();
            assert!(shaken > 0.01, "the frame's camera turned {shaken} degrees");
            let pick = PickSnapshot::from_frame(&frame, &scene, camera, &mut PickCache::default());
            assert_eq!(pick.camera, camera);
            let bounds = pick.geometry.bounds[&object];
            let top = bounds.center().with_z(bounds.max.z - 0.02);
            let ndc = camera.project(top, viewport.x / viewport.y);
            let at = Vec2::new(
                (ndc.x + 1.0) / 2.0 * viewport.x,
                (1.0 - ndc.y) / 2.0 * viewport.y,
            );
            assert_eq!(pick.pick(at, viewport), Some(object.clone()));
            let ray = pick.ray(at, viewport);
            let ray = (ray.origin, ray.dir);
            assert_eq!(*still.get_or_insert(ray), ray);
        }
    }

    fn deck(camera: Camera, geometry: scene_desc::Geometry) -> scene_desc::Scene {
        scene_desc::Scene {
            id: "pick".into(),
            times: vec![0.0],
            editing: true,
            aim_arrows: false,
            camera: scene_desc::CameraPose {
                position: coords::three_from_world(camera.position()).to_array(),
                target: coords::three_from_world(camera.target).to_array(),
            },
            render: scene_desc::RenderSettings::dark_stage(50.0, 0.5),
            selected_fixture_ids: Vec::new(),
            editor: Default::default(),
            fixtures: Vec::new(),
            state: std::collections::BTreeMap::new(),
            pieces: vec![scene_desc::Piece {
                id: "deck".into(),
                geometry,
                kind: "floor".into(),
                pos: [1.0, 2.0, 3.0],
                rot: [0.0, 0.0, 0.6],
                scale: 1.0,
            }],
        }
    }

    #[test]
    fn a_part_its_model_shears_is_picked_where_it_is_drawn() {
        let mut glb = luma_scene::mesh::Glb::solid(
            luma_scene::mesh::box_mesh(Vec3::splat(2.0)),
            Default::default(),
        );
        // Stretched after it was turned, which no scale and turn can say.
        glb.nodes[0].local = Mat4::from_scale(Vec3::new(3.0, 1.0, 1.0))
            * Mat4::from_rotation_z(std::f32::consts::FRAC_PI_4);
        let camera = Camera::default();
        let scene = deck(
            camera,
            scene_desc::Geometry::Model(scene_desc::Model::new(
                FileHash::of(b"sheared").into(),
                Some(Arc::new(glb)),
            )),
        );
        let mut library = assets::Library::new("");
        let frame = luma_render::build_frame_with(
            &scene,
            &Default::default(),
            &|_, _| None,
            0.0,
            &mut library,
        )
        .unwrap();
        let pick = PickSnapshot::from_frame(&frame, &scene, camera, &mut PickCache::default());
        let object = EditorObject::StagePiece("deck".into());
        let drawn = picked_draws(&frame)
            .find(|draw| draw.editor_object.as_ref() == Some(&object))
            .unwrap();
        let viewport = Vec2::new(1200.0, 800.0);
        for corner in Aabb::new(Vec3::splat(-0.95), Vec3::splat(0.95)).corners() {
            let inside = drawn.model.transform_point3(corner);
            let ndc = camera.project(inside, viewport.x / viewport.y);
            let at = (ndc.truncate() * Vec2::new(0.5, -0.5) + 0.5) * viewport;
            assert_eq!(pick.pick(at, viewport).as_ref(), Some(&object), "{corner}");
        }
    }

    #[test]
    fn the_pick_geometry_is_reused_until_a_draw_moves() {
        let camera = Camera::default();
        let mut scene = deck(
            camera,
            scene_desc::Geometry::mesh("stage_lab/stage_praticavel_2x1x1.glb"),
        );
        let mut library = assets::Library::new(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../resources/meshes"),
        );
        let mut cache = PickCache::default();
        let mut snapshot = |scene: &scene_desc::Scene, cache: &mut PickCache| {
            let frame = luma_render::build_frame_with(
                scene,
                &Default::default(),
                &|_, _| None,
                0.0,
                &mut library,
            )
            .unwrap();
            PickSnapshot::from_frame(&frame, scene, camera, cache)
        };
        let first = snapshot(&scene, &mut cache);
        let again = snapshot(&scene, &mut cache);
        assert!(
            Arc::ptr_eq(&first.geometry, &again.geometry),
            "an unchanged draw list must not rebuild the hit-test geometry"
        );
        scene.pieces[0].pos[0] = 4.0;
        let moved = snapshot(&scene, &mut cache);
        assert!(
            !Arc::ptr_eq(&again.geometry, &moved.geometry),
            "a moved piece must rebuild it"
        );
        assert!(
            Arc::ptr_eq(&again.geometry.topology, &moved.geometry.topology),
            "a moved piece draws the same meshes for the same object, so it keeps them"
        );
        let object = EditorObject::StagePiece("deck".into());
        assert_ne!(
            again.geometry.bounds[&object].min, moved.geometry.bounds[&object].min,
            "the rebuilt bounds must follow the piece"
        );
    }
}
