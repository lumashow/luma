//! Nodes hung by a transform: they stand exactly where it says, follow their
//! parent, carry socketed children and are carried by socketed parents.

use std::f64::consts::{FRAC_PI_2, PI};

use glam::{DMat4, DQuat, DVec3, EulerRot};
use luma_scene::catalog::FIXTURE_CLAMP_SOCKET;
use luma_scene::venue::{
    resolve, Attachment, Edge, EdgeError, LocalTransform, Node, NodeKind, ResolvedVenue,
    TransformError, VenueGraph, FLOOR_SOCKET, MAX_OFFSET_M, RIG_SOCKET,
};

use crate::venue_poses::catalog;

const DECK: &str = "stage_lab/stage_praticavel_2x1x1.glb";
const SPEAKER: &str = "stage_lab/speaker_dbr15.glb";
const TRUSS: &str = "truss/straight";

fn node(id: &str, kind: NodeKind, catalog_ref: Option<&str>, params: &[(&str, f64)]) -> Node {
    Node {
        id: id.into(),
        kind,
        catalog_ref: catalog_ref.map(Into::into),
        label: None,
        params: params
            .iter()
            .map(|(key, value)| ((*key).to_string(), *value))
            .collect(),
    }
}

/// A deck turned on the floor, at `(u, v)`.
fn room(u: f64, v: f64, yaw: f64) -> VenueGraph {
    let mut graph = VenueGraph::new(node("venue", NodeKind::Venue, None, &[]));
    put(
        &mut graph,
        node("deck", NodeKind::Stage, Some(DECK), &[("u", u), ("v", v)]),
        Edge::mated("venue", "bottom", FLOOR_SOCKET, yaw),
    );
    graph
}

fn put(graph: &mut VenueGraph, node: Node, edge: Edge) {
    let id = node.id.clone();
    graph.insert(node);
    graph
        .attach(&id, edge, catalog())
        .unwrap_or_else(|e| panic!("{id}: {e}"));
}

/// Turned about all three axes and off every one of them.
fn askew(x: f64, y: f64, z: f64) -> LocalTransform {
    LocalTransform::new(
        DVec3::new(x, y, z),
        DQuat::from_euler(EulerRot::XYZ, 0.7, -1.2, 2.3),
    )
    .unwrap()
}

fn world(solved: &ResolvedVenue, id: &str) -> DMat4 {
    solved
        .pose(id)
        .unwrap_or_else(|| panic!("{id} has no pose"))
        .world
}

#[test]
fn a_free_node_stands_at_its_transform_from_its_parent_and_follows_it() {
    let placed = |u, v, yaw| {
        let mut graph = room(u, v, yaw);
        // Free on a socketed parent, a socketed piece on that, and a free
        // light on the socketed piece: every kind of link in one chain. The
        // first names no catalog entry at all, as an imported mesh does not.
        put(
            &mut graph,
            node("stick", NodeKind::Run, Some(TRUSS), &[("span", 3.0)]),
            Edge::free("deck", askew(0.4, 2.0, -1.5)),
        );
        put(
            &mut graph,
            node("next", NodeKind::Run, Some(TRUSS), &[("span", 2.0)]),
            Edge::mated("stick", "end_a", "end_b", 0.0),
        );
        put(
            &mut graph,
            node("light", NodeKind::Fixture, Some("fixture:any"), &[]),
            Edge::free("next", askew(-0.2, -0.3, 0.1)),
        );
        let solved = resolve(&graph, catalog());
        assert!(solved.warnings().is_empty(), "{:?}", solved.warnings());
        solved
    };

    let before = placed(1.0, -2.0, 0.3);
    assert!(world(&before, "stick").abs_diff_eq(
        world(&before, "deck") * askew(0.4, 2.0, -1.5).matrix(),
        1e-12
    ));
    assert!(world(&before, "light").abs_diff_eq(
        world(&before, "next") * askew(-0.2, -0.3, 0.1).matrix(),
        1e-12
    ));

    // Move and turn the deck: everything above it moves by the same rigid
    // motion, whichever way it is attached.
    let after = placed(-4.0, 1.5, 2.1);
    let motion = world(&after, "deck") * world(&before, "deck").inverse();
    assert!(!motion.abs_diff_eq(DMat4::IDENTITY, 0.1));
    for id in ["stick", "next", "light"] {
        assert!(
            world(&after, id).abs_diff_eq(motion * world(&before, id), 1e-9),
            "{id} did not follow the deck"
        );
    }
}

/// The surface parameters belong to a socket joint. A leftover one moves
/// nothing, so a placement has one source.
#[test]
fn surface_parameters_do_not_move_a_free_node() {
    let at = |params: &[(&str, f64)]| {
        let mut graph = room(0.0, 0.0, 0.0);
        let piece = node("piece", NodeKind::Piece, Some(SPEAKER), params);
        let edge = Edge::free("deck", askew(1.0, 1.0, 1.0));
        assert!(!piece
            .parameter_names(Some(&edge))
            .iter()
            .any(|name| ["u", "v", "trim", "yaw"].contains(name)));
        put(&mut graph, piece, edge);
        world(&resolve(&graph, catalog()), "piece")
    };
    assert_eq!(at(&[]), at(&[("u", 3.0), ("v", 2.0), ("trim", 5.0)]));
}

#[test]
fn a_node_handed_to_another_parent_stays_where_it_stands() {
    let mut graph = room(1.5, -2.25, 0.4);
    put(
        &mut graph,
        node("flown", NodeKind::Run, Some(TRUSS), &[("trim", 6.0)]),
        Edge::mated("venue", "seat", RIG_SOCKET, 1.0),
    );
    put(
        &mut graph,
        node(
            "light",
            NodeKind::Fixture,
            Some("fixture:any"),
            &[("pan", 0.6), ("tilt", 0.9)],
        ),
        Edge::mated("flown", FIXTURE_CLAMP_SOCKET, "face_-y", 0.0),
    );
    put(
        &mut graph,
        node("rider", NodeKind::Piece, Some(SPEAKER), &[]),
        Edge::free("flown", askew(0.0, 1.0, 0.0)),
    );
    let before = resolve(&graph, catalog());

    for parent in ["deck", "venue", "flown"] {
        for id in ["light", "rider"] {
            let mount = before.pose(id).unwrap().mount();
            let transform = LocalTransform::between(world(&before, parent), mount).unwrap();
            graph
                .attach(id, Edge::free(parent, transform), catalog())
                .unwrap_or_else(|e| panic!("{id} on {parent}: {e}"));
            let after = resolve(&graph, catalog());
            assert_eq!(after.pose(id).unwrap().parent.as_deref(), Some(parent));
            assert!(
                world(&after, id).abs_diff_eq(world(&before, id), 1e-9),
                "{id} moved when it was handed to {parent}"
            );
        }
    }
}

/// A light keeps its rest aim under a transform: the aim turns the head, not
/// the mount, as it does on a clamp.
#[test]
fn a_free_light_aims_off_its_own_mount() {
    let place = |params: &[(&str, f64)]| {
        let mut graph = room(0.0, 0.0, 0.0);
        put(
            &mut graph,
            node("light", NodeKind::Fixture, Some("fixture:any"), params),
            Edge::free("deck", askew(0.0, 3.0, 0.0)),
        );
        resolve(&graph, catalog()).pose("light").unwrap().clone()
    };
    let (rest, aimed) = (place(&[]), place(&[("pan", 0.6), ("tilt", 0.9)]));
    assert!(aimed.mount().abs_diff_eq(rest.world, 1e-12));
    let beam = |world: DMat4| world.transform_vector3(DVec3::NEG_Y);
    assert!(
        (beam(aimed.world).dot(beam(rest.world)) - 0.9_f64.cos()).abs() < 1e-9,
        "the beam is not its tilt off rest"
    );
}

/// A free piece takes up no socket, its own or its parent's, and one with no
/// geometry in the catalog still stands where it was put.
#[test]
fn a_free_node_uses_no_socket_and_needs_no_geometry() {
    let mut graph = room(0.0, 0.0, 0.0);
    let transform = askew(2.0, 1.0, 0.0);
    put(
        &mut graph,
        node("stick", NodeKind::Run, Some(TRUSS), &[]),
        Edge::free("deck", transform),
    );
    put(
        &mut graph,
        node("mesh", NodeKind::Piece, Some("imported/none.glb"), &[]),
        Edge::free("deck", transform),
    );
    let solved = resolve(&graph, catalog());
    let open: Vec<&str> = solved
        .dangling()
        .iter()
        .filter(|end| end.node == "stick")
        .map(|end| end.socket.as_str())
        .collect();
    assert_eq!(open, ["end_a", "end_b"]);
    assert_eq!(world(&solved, "mesh"), world(&solved, "stick"));
}

/// What a light carries hangs on its mount. The light can be moved and turned,
/// and everything on it goes too, a light on a light among it; aiming it moves
/// nothing, because nothing says which part of it they ride on.
#[test]
fn a_light_carries_its_children_by_its_mount_and_not_its_aim() {
    let placed = |at: LocalTransform, aim: &[(&str, f64)]| {
        let mut graph = room(1.0, -2.0, 0.3);
        let light = |id, params| node(id, NodeKind::Fixture, Some("fixture:any"), params);
        put(&mut graph, light("light", aim), Edge::free("deck", at));
        put(
            &mut graph,
            node("flag", NodeKind::Piece, Some("imported/none.glb"), &[]),
            Edge::free("light", askew(0.1, -0.4, 0.2)),
        );
        put(
            &mut graph,
            light("rider", &[("tilt", 0.5)]),
            Edge::free("flag", askew(0.0, 0.3, -0.1)),
        );
        put(
            &mut graph,
            light("third", &[]),
            Edge::free("rider", askew(-0.2, 0.0, 0.5)),
        );
        let solved = resolve(&graph, catalog());
        for id in ["flag", "rider", "third"] {
            let edge = graph.edge(id).unwrap();
            let Attachment::Free { at, .. } = &edge.attachment else {
                panic!("{edge:?}");
            };
            let mount = |id: &str| solved.pose(id).unwrap().mount();
            assert!(mount(id).abs_diff_eq(mount(&edge.parent) * at.matrix(), 1e-12));
        }
        solved
    };

    let rest = placed(askew(0.0, 3.0, 0.0), &[]);
    let aimed = placed(askew(0.0, 3.0, 0.0), &[("pan", 0.6), ("tilt", 0.9)]);
    assert!(!world(&aimed, "light").abs_diff_eq(world(&rest, "light"), 0.1));
    let moved = placed(askew(-4.0, 1.0, 2.0), &[]);
    let motion = world(&moved, "light") * world(&rest, "light").inverse();
    for id in ["flag", "rider", "third"] {
        assert_eq!(world(&aimed, id), world(&rest, id), "{id} rode the head");
        assert!(world(&moved, id).abs_diff_eq(motion * world(&rest, id), 1e-9));
    }
}

/// A light is a parent like any other to the graph's own rules: nothing loops
/// through one, nothing is bolted to one, and what it carries goes with it.
#[test]
fn a_light_that_carries_keeps_the_rules_of_the_graph() {
    let mut graph = room(0.0, 0.0, 0.0);
    let hang = |parent: &str| Edge::free(parent, LocalTransform::IDENTITY);
    for (id, parent) in [("light", "deck"), ("rider", "light"), ("third", "rider")] {
        put(
            &mut graph,
            node(id, NodeKind::Fixture, Some("fixture:any"), &[]),
            hang(parent),
        );
    }
    for (child, parent) in [("light", "third"), ("light", "light"), ("rider", "third")] {
        assert!(matches!(
            graph.attach(child, hang(parent), catalog()),
            Err(EdgeError::Cycle { .. })
        ));
    }
    let bolted = Edge::mated("light", FIXTURE_CLAMP_SOCKET, FIXTURE_CLAMP_SOCKET, 0.0);
    assert!(matches!(
        graph.attach("third", bolted, catalog()),
        Err(EdgeError::Polarity { .. })
    ));
    assert_eq!(graph.edge("third"), Some(&hang("rider")));

    // Handed to the deck, the middle one takes its own and leaves the light.
    graph.attach("rider", hang("deck"), catalog()).unwrap();
    graph.remove("light");
    assert!(graph.node("light").is_none() && graph.node("third").is_some());
    graph.remove("rider");
    assert!(graph.node("third").is_none() && graph.node("deck").is_some());
}

#[test]
fn a_free_array_spreads_along_its_own_axis() {
    let mut graph = room(0.0, 0.0, 0.0);
    put(
        &mut graph,
        node(
            "wall",
            NodeKind::Array,
            Some(SPEAKER),
            &[("count", 3.0), ("span", 4.0)],
        ),
        Edge::free("deck", askew(0.0, 1.0, 0.0)),
    );
    let solved = resolve(&graph, catalog());
    let anchor = world(&solved, "wall");
    for (member, along) in [("wall#0", -2.0), ("wall#1", 0.0), ("wall#2", 2.0)] {
        assert!(world(&solved, member)
            .abs_diff_eq(anchor * DMat4::from_translation(DVec3::X * along), 1e-12));
    }
}

#[test]
fn a_free_placement_is_refused_where_nothing_can_hang() {
    let mut graph = room(0.0, 0.0, 0.0);
    let hang = |parent: &str| Edge::free(parent, LocalTransform::IDENTITY);
    put(
        &mut graph,
        node("wall", NodeKind::Array, Some(SPEAKER), &[]),
        hang("deck"),
    );
    put(
        &mut graph,
        node("light", NodeKind::Fixture, Some("fixture:any"), &[]),
        hang("deck"),
    );
    put(
        &mut graph,
        node("rider", NodeKind::Piece, Some(SPEAKER), &[]),
        hang("deck"),
    );
    for (child, parent, refusal) in [
        ("rider", "wall", EdgeError::ParentIsArray("wall".into())),
        ("rider", "gone", EdgeError::UnknownParent("gone".into())),
        ("gone", "deck", EdgeError::UnknownNode("gone".into())),
        ("venue", "deck", EdgeError::RootHasNoParent),
        (
            "deck",
            "rider",
            EdgeError::Cycle {
                child: "deck".into(),
                parent: "rider".into(),
            },
        ),
    ] {
        let before = graph.edge(child).cloned();
        assert_eq!(graph.attach(child, hang(parent), catalog()), Err(refusal));
        assert_eq!(
            graph.edge(child),
            before.as_ref(),
            "a refusal moved {child}"
        );
    }
}

#[test]
fn only_a_finite_rigid_transform_is_a_placement() {
    let turn = DQuat::from_rotation_y(0.3);
    for bad in [f64::NAN, f64::INFINITY, MAX_OFFSET_M * 2.0] {
        assert_eq!(
            LocalTransform::new(DVec3::new(0.0, bad, 0.0), turn),
            Err(TransformError::OutOfRange)
        );
    }
    for rotation in [
        DQuat::from_xyzw(0.0, 0.0, 0.0, f64::NAN),
        DQuat::from_xyzw(f64::INFINITY, 0.0, 0.0, 1.0),
    ] {
        assert_eq!(
            LocalTransform::new(DVec3::ZERO, rotation),
            Err(TransformError::OutOfRange)
        );
    }
    for rotation in [
        DQuat::from_xyzw(0.0, 0.0, 0.0, 0.0),
        DQuat::from_xyzw(0.0, 0.0, 0.0, 2.0),
    ] {
        assert_eq!(
            LocalTransform::new(DVec3::ZERO, rotation),
            Err(TransformError::NotRigid)
        );
    }
    let mut projective = DMat4::IDENTITY;
    projective.x_axis.w = 0.5;
    for matrix in [
        DMat4::from_scale(DVec3::splat(2.0)),
        DMat4::from_scale(DVec3::new(-1.0, 1.0, 1.0)),
        DMat4::ZERO,
        projective,
    ] {
        assert_eq!(
            LocalTransform::from_matrix(matrix),
            Err(TransformError::NotRigid)
        );
    }
    assert_eq!(
        LocalTransform::from_matrix(DMat4::NAN),
        Err(TransformError::OutOfRange)
    );
    // Half turns and the gimbal pole are rotations like any other.
    for rotation in [
        DQuat::from_rotation_x(PI),
        DQuat::from_rotation_z(PI),
        DQuat::from_euler(EulerRot::XYZ, 0.4, FRAC_PI_2, 1.1),
    ] {
        let matrix = DMat4::from_rotation_translation(rotation, DVec3::new(1.0, 2.0, 3.0));
        let back = LocalTransform::from_matrix(matrix).unwrap().matrix();
        assert!(back.abs_diff_eq(matrix, 1e-12), "{matrix:?}");
    }
}

#[test]
fn a_placement_reads_back_as_itself_and_a_mixed_one_does_not_read() {
    let free = Edge::free("deck", askew(0.1, 1.0 / 3.0, -2.0));
    let mated = Edge::mated("deck", "bottom", "top", 0.25);
    let held = Edge {
        attachment: Attachment::Free {
            at: askew(0.1, 1.0 / 3.0, -2.0),
            geometry: Some("Base.Head".into()),
        },
        ..free.clone()
    };
    for edge in [&free, &held, &mated] {
        let text = serde_json::to_string(edge).unwrap();
        let back: Edge = serde_json::from_str(&text).unwrap();
        assert_eq!(back.parent, edge.parent);
        match (&back.attachment, &edge.attachment) {
            // JSON holds a number to its last bit but one.
            (
                Attachment::Free { at: back, geometry },
                Attachment::Free {
                    at: sent,
                    geometry: on,
                },
            ) => {
                assert!(back.matrix().abs_diff_eq(sent.matrix(), 1e-15));
                assert_eq!(geometry, on);
            }
            (back, sent) => assert_eq!(back, sent),
        }
    }
    // What a venue template and a snapshot written before transforms hold.
    let stored = r#"{"parent":"deck","mySocket":"bottom","theirSocket":"top","roll":0.25}"#;
    assert_eq!(serde_json::from_str::<Edge>(stored).unwrap(), mated);

    for broken in [
        r#"{"parent":"deck"}"#,
        r#"{"transform":[0,0,0,0,0,0,1]}"#,
        r#"{"parent":"deck","mySocket":"bottom","theirSocket":"top"}"#,
        r#"{"parent":"deck","roll":0.0,"transform":[0,0,0,0,0,0,1]}"#,
        r#"{"parent":"deck","mySocket":"bottom","theirSocket":"top","roll":0.25,"parentGeometry":"Head"}"#,
        r#"{"parent":"deck","transform":[0,0,0,0,0,1]}"#,
        r#"{"parent":"deck","transform":[0,0,0,0,0,0,0]}"#,
        r#"{"parent":"deck","transform":[null,0,0,0,0,0,1]}"#,
        r#"{"parent":"deck","transform":[1e999,0,0,0,0,0,1]}"#,
    ] {
        assert!(
            serde_json::from_str::<Edge>(broken).is_err(),
            "{broken} was read as a placement"
        );
    }
}
