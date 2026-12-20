use super::*;

/// The camera is all these tests read.
pub(super) fn empty_pick(camera: Camera) -> PickSnapshot {
    PickSnapshot {
        camera,
        geometry: Arc::new(PickGeometry {
            graph: SceneGraph::new(),
            meshes: Vec::new(),
            objects: Vec::new(),
            ordered: Vec::new(),
            anchors: HashMap::new(),
            bounds: HashMap::new(),
            mesh_keys: Vec::new(),
            draws: Vec::new(),
        }),
        gizmo_pivot: None,
        gizmo_space: Default::default(),
    }
}

pub(super) fn visualizer(build: Option<crate::stage::Build>, pick: PickSnapshot) -> Visualizer {
    let camera = pick.camera;
    Visualizer {
        venue_id: "venue".into(),
        venue_name: "Venue".into(),
        models: Default::default(),
        model_batch: Arc::new(()),
        told_lost: Vec::new(),
        subject: None,
        lit: None,
        bass: None,
        motors: Default::default(),
        gpu_enabled: false,
        status: Status::Loading,
        camera,
        framing: Default::default(),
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
        selection: Default::default(),
        gizmo_mode: Default::default(),
        gizmo_hover: None,
        size: Vec2::new(1200.0, 800.0),
        viewport_origin: Default::default(),
        device: None,
        venue_environment: Default::default(),
        render_controls: RenderControls::new(Default::default()),
        settings: Default::default(),
        settings_page: Default::default(),
        view_menu_open: false,
        presentation: false,
        bottom_bar_visible: false,
        environment_edited: false,
        haze_edited: false,
        fps_panel: Default::default(),
        exporting: false,
        build,
        rig_generation: 0,
        rigging: false,
        work_light: luma_scene::environment::WORK_LIGHT,
        stage: Rc::new(RefCell::new(Stage {
            displayed_pick: Some(pick),
            ..Default::default()
        })),
    }
}

/// A venue with nothing in it.
pub(super) fn empty_rig() -> Rig {
    use luma_lib::models::venue_graph::{VenueGraphRows, VenueNode};
    Rig {
        fixtures: Vec::new(),
        venue: Default::default(),
        definitions: HashMap::new(),
        environment: Default::default(),
        haze: Default::default(),
        lasers: Default::default(),
        rows: VenueGraphRows {
            nodes: vec![VenueNode {
                id: "venue".into(),
                venue_id: "venue".into(),
                kind: "venue".into(),
                catalog_ref: None,
                label: None,
                placement: None,
                role: None,
                focus: None,
            }],
            ..Default::default()
        },
    }
}
