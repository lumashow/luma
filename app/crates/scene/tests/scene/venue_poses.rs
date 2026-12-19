//! "Is every piece where the graph says", asked of one room built every way a
//! node can be placed.
//!
//! It runs against the shipped meshes rather than stubs because a resolved
//! pose is the resolver *and* the geometry: a truss end frame comes from the
//! generator and a deck's corners come from a measured GLB, so a test that
//! stubbed either would check half the answer. That makes this the one place
//! the whole chain — catalog, generator, sockets, solve — is checked end to end.

use std::collections::BTreeSet;

use glam::{DMat3, DVec3};
use luma_scene::catalog::{VenueSockets, FIXTURE_CLAMP_SOCKET};
use luma_scene::snap::WORLD_UP;
use luma_scene::sockets::{Polarity, ResolvedSocket};
use luma_scene::venue::{
    resolve, sockets_of, ConstraintStatus, Edge, LocalTransform, Node, NodeKind, Params,
    ResolvedVenue, VenueGraph, Warning, CONSTRAINT_TOLERANCE_M, FLOOR_SOCKET, RIG_SOCKET,
};
use luma_scene::venue_tiles::TileMap;

fn node(id: &str, kind: NodeKind, catalog_ref: &str, params: &[(&str, f64)]) -> Node {
    let mut p = Params::default();
    for (key, value) in params {
        p.set(*key, *value);
    }
    Node {
        id: id.into(),
        kind,
        catalog_ref: Some(catalog_ref.into()),
        label: None,
        params: p,
    }
}

/// One venue exercising every way a node can be placed.
///
/// Deliberately asymmetric and off-axis: a rig sitting at the origin with every
/// yaw at zero would let a sign error, an axis swap or a dropped `trim` through
/// unnoticed, which is the class of bug this family exists to catch.
fn venue() -> VenueGraph {
    let sockets = catalog();
    let mut graph = VenueGraph::new(Node {
        id: "venue".into(),
        kind: NodeKind::Venue,
        catalog_ref: None,
        label: Some("Golden room".into()),
        params: Params::default(),
    });

    let attach = |graph: &mut VenueGraph, node: Node, edge: Edge| {
        let id = node.id.clone();
        graph.insert(node);
        graph
            .attach(&id, edge, sockets)
            .unwrap_or_else(|e| panic!("{id}: {e}"));
    };
    let on_floor = |my_socket: &str, yaw: f64| Edge::mated("venue", my_socket, FLOOR_SOCKET, yaw);

    // A deck on the floor, yawed off-axis, with a second deck butted onto its
    // right edge — the edge-mode joint, which is the one that used to tie an
    // upside-down pose with the correct one.
    attach(
        &mut graph,
        node(
            "deck_a",
            NodeKind::Stage,
            "stage_lab/stage_praticavel_2x1x1.glb",
            &[("u", 1.5), ("v", -2.25), ("trim", 0.0)],
        ),
        on_floor("bottom", 0.4),
    );
    attach(
        &mut graph,
        node(
            "deck_b",
            NodeKind::Stage,
            "stage_lab/stage_praticavel_1x1.glb",
            &[],
        ),
        Edge::mated("deck_a", "edge_left", "edge_right", 0.0),
    );

    // A generated truss standing on a deck corner, at a span the palette does
    // not default to — so a node whose params are ignored is the wrong length.
    attach(
        &mut graph,
        node("tower", NodeKind::Tower, "truss/straight", &[("span", 4.5)]),
        Edge::mated("deck_a", "end_a", "corner_fl", 0.0),
    );
    // A corner block on top of it, then a run out of the corner.
    attach(
        &mut graph,
        node("corner", NodeKind::Piece, "truss/corner", &[]),
        Edge::mated("tower", "face_-x", "end_b", 0.0),
    );
    attach(
        &mut graph,
        node("run", NodeKind::Run, "truss/straight", &[("span", 6.0)]),
        Edge::mated("corner", "end_a", "face_-z", 0.0),
    );

    // A second stick standing on the far corner, bolted at one end and open at
    // the other. Every other truss end in this room is claimed by a joint or by
    // the far-end check below, so without it the room has no open `TrussEnd`
    // at all — the one thing `dangling()` exists to report.
    attach(
        &mut graph,
        node("post", NodeKind::Tower, "truss/straight", &[("span", 2.0)]),
        Edge::mated("deck_a", "end_a", "corner_br", 0.0),
    );

    // A fixture on the grid — flown, beam down — and one on the floor, beam up.
    attach(
        &mut graph,
        node(
            "flown",
            NodeKind::Fixture,
            "fixture:flown",
            &[("u", -1.0), ("v", 3.0), ("trim", 6.5)],
        ),
        Edge::mated("venue", FIXTURE_CLAMP_SOCKET, RIG_SOCKET, 0.0),
    );
    attach(
        &mut graph,
        node(
            "uplight",
            NodeKind::Fixture,
            "fixture:uplight",
            &[("u", 2.0), ("v", 0.5)],
        ),
        on_floor(FIXTURE_CLAMP_SOCKET, 1.1),
    );
    // A third, hung off the same grid but aimed off its rest direction. Both
    // angles are non-zero and neither is a right angle, so a dropped `pan`, a
    // dropped `tilt` and the two swapped all move its beam.
    attach(
        &mut graph,
        node(
            "aimed",
            NodeKind::Fixture,
            "fixture:aimed",
            &[
                ("u", 1.0),
                ("v", -2.0),
                ("trim", 5.0),
                ("pan", 0.6),
                ("tilt", 0.9),
            ],
        ),
        Edge::mated("venue", FIXTURE_CLAMP_SOCKET, RIG_SOCKET, 0.0),
    );

    // A stick flown from the rig plane, with a head on its underside.
    //
    // The rig faces *down*, and a face mate opposes the two normals, so seating
    // a piece on it used to turn the piece over — which quietly made `face_-y`
    // the top of every flown truss and pointed a whole rig at the roof. A piece
    // hangs under a down-facing host instead: `flown_truss` keeps its own up,
    // and `under_truss` beams straight down — see
    // `a_head_under_a_flown_stick_beams_down`.
    attach(
        &mut graph,
        node(
            "flown_truss",
            NodeKind::Run,
            "truss/straight",
            &[("span", 3.0)],
        ),
        Edge::mated("venue", "seat", RIG_SOCKET, 0.0),
    );
    attach(
        &mut graph,
        node("under_truss", NodeKind::Fixture, "fixture:under", &[]),
        Edge::mated("flown_truss", FIXTURE_CLAMP_SOCKET, "face_-y", 0.0),
    );

    // An array of five speakers spread over four metres of the deck top.
    attach(
        &mut graph,
        node(
            "wall",
            NodeKind::Array,
            "stage_lab/speaker_dbr15.glb",
            &[("count", 5.0), ("span", 4.0), ("u", 0.0), ("v", 0.0)],
        ),
        on_floor("mount", 0.0),
    );

    // A far end: the run's open end checked against the tower it started from.
    // Violated by construction — the run goes nowhere near it — which is the
    // status most worth checking, because "satisfied" is also what a check
    // that never ran looks like.
    graph
        .constrain(
            luma_scene::venue::Constraint {
                node: "run".into(),
                my_socket: "end_b".into(),
                target_node: "tower".into(),
                target_socket: "end_a".into(),
            },
            catalog(),
        )
        .expect("both truss ends exist and mate");

    graph
}

/// The supply, and the one clamp a fixture hangs by — which has a length, so
/// a housing stands off its host rather than through it.
///
/// There is no fixture bundle here, so every `fixture:*` ref is answered with
/// [`luma_scene::catalog::StatedHousing::stock_head`].
pub(crate) struct Sockets(VenueSockets);

impl luma_scene::venue::NodeSockets for Sockets {
    fn is_known(&self, node: &Node) -> bool {
        luma_scene::venue::NodeSockets::is_known(&self.0, node)
    }

    fn sockets(&self, node: &Node) -> Vec<luma_scene::sockets::ResolvedSocket> {
        self.0.sockets(node)
    }
}

pub(crate) fn catalog() -> &'static Sockets {
    static SOCKETS: std::sync::OnceLock<Sockets> = std::sync::OnceLock::new();
    SOCKETS.get_or_init(|| {
        Sockets(
            VenueSockets::load(
                luma_scene::meshes_root(),
                std::sync::Arc::new(luma_scene::catalog::StatedHousing::stock_head()),
            )
            .expect("the catalog resolves against the shipped meshes"),
        )
    })
}

/// The standoff of the stock head every `fixture:*` ref is answered with, so a
/// test can name it instead of hard-coding a number the mesh decides.
fn standoff() -> f64 {
    let clamp = luma_scene::venue::NodeSockets::sockets(
        catalog(),
        &node("probe", NodeKind::Fixture, "fixture:probe", &[]),
    );
    clamp[0].position.y
}

/// `name` on `node`, as the supply resolves it at the node's own parameters.
fn socket_of(graph: &VenueGraph, node: &str, name: &str) -> ResolvedSocket {
    let node = graph
        .node(node)
        .unwrap_or_else(|| panic!("{node} is in the graph"));
    sockets_of(catalog(), node)
        .into_iter()
        .find(|s| s.name == name)
        .unwrap_or_else(|| panic!("{} has no {name}", node.id))
}

/// Where `name` on `node` is in the room, after the solve.
fn world_socket(solved: &ResolvedVenue, graph: &VenueGraph, node: &str, name: &str) -> DVec3 {
    solved
        .pose(node)
        .unwrap_or_else(|| panic!("{node} is placed"))
        .world
        .transform_point3(socket_of(graph, node, name).position)
}

#[test]
fn two_solves_are_identical() {
    let graph = venue();
    assert_eq!(
        format!("{:?}", resolve(&graph, catalog())),
        format!("{:?}", resolve(&graph, catalog()))
    );
}

/// Every node in the graph is in the room exactly once, under the parent its
/// edge names, with a pose that is a finite rigid motion; an array's members
/// follow it; and nothing had to be decided for the caller.
#[test]
fn every_node_is_placed_once_under_its_parent_with_a_rigid_pose() {
    let graph = venue();
    let solved = resolve(&graph, catalog());
    assert!(solved.warnings().is_empty(), "{:?}", solved.warnings());

    let mut placed = BTreeSet::new();
    for pose in solved.poses() {
        assert!(
            placed.insert(pose.node.clone()),
            "{} is placed twice",
            pose.node
        );
        let parent = match pose.array_index {
            Some(_) => pose
                .node
                .split_once('#')
                .map(|(array, _)| array.to_string()),
            None => graph.edge(&pose.node).map(|edge| edge.parent.clone()),
        };
        assert_eq!(pose.parent, parent, "{}", pose.node);

        assert!(pose.world.is_finite(), "{}", pose.node);
        let basis = DMat3::from_mat4(pose.world);
        assert!(
            (basis.transpose() * basis).abs_diff_eq(DMat3::IDENTITY, 1e-9)
                && (basis.determinant() - 1.0).abs() < 1e-9,
            "{} is not a rigid pose: {basis:?}",
            pose.node
        );
        assert_eq!(pose.world.row(3), glam::DVec4::W, "{}", pose.node);
    }
    for node in graph.nodes() {
        assert!(placed.contains(&node.id), "{} is not in the room", node.id);
    }
}

/// Where a joint seats its piece: the held socket on the host's socket,
/// moved `u` and `v` across the host surface (along its tangent, and its
/// normal crossed with the tangent) and lifted `trim` along world up.
///
/// The aimed light is left out because its pose carries its head's turn, and
/// so does not hold its clamp where the clamp is.
#[test]
fn every_joint_seats_its_socket_where_its_parameters_say() {
    let graph = venue();
    let solved = resolve(&graph, catalog());
    let mut seated = 0;
    for (node, edge) in graph.relations() {
        let mate = edge.mate().expect("every node of this rig is bolted");
        if node.params.lookup("pan").is_some() || node.params.lookup("tilt").is_some() {
            continue;
        }
        let parent = solved
            .pose(&edge.parent)
            .expect("the parent is placed")
            .world;
        let host = socket_of(&graph, &edge.parent, &mate.their_socket);
        let normal = host.normal.normalize();
        let across = (host.tangent - normal * normal.dot(host.tangent)).normalize();
        let along = normal.cross(across);
        let param = |key: &str| node.params.get(key, 0.0);
        let seat = parent.transform_point3(host.position)
            + parent.transform_vector3(across * param("u") + along * param("v"))
            + WORLD_UP * param("trim");

        let held = world_socket(&solved, &graph, &node.id, &mate.my_socket);
        assert!(
            held.abs_diff_eq(seat, 1e-9),
            "{}'s {} is at {held}, not on its seat {seat} on {}'s {}",
            node.id,
            mate.my_socket,
            edge.parent,
            mate.their_socket
        );
        seated += 1;
    }
    assert!(seated > 0, "the rig lost its joints");
}

/// A generated truss is as long as its `span`; one stood on a deck corner
/// stands straight up, and one run out of a corner block or flown off the grid
/// lies level.
#[test]
fn a_truss_is_as_long_as_its_span_and_stands_or_lies_as_hung() {
    let graph = venue();
    let solved = resolve(&graph, catalog());
    for (id, standing) in [
        ("tower", true),
        ("post", true),
        ("run", false),
        ("flown_truss", false),
    ] {
        let span = graph.node(id).expect("in the rig").params.get("span", 0.0);
        let a = world_socket(&solved, &graph, id, "end_a");
        let b = world_socket(&solved, &graph, id, "end_b");
        assert!(
            ((b - a).length() - span).abs() < 1e-9,
            "{id}: {} long",
            (b - a).length()
        );
        if standing {
            assert!(
                (b - a).abs_diff_eq(WORLD_UP * span, 1e-9),
                "{id} leans: {}",
                b - a
            );
        } else {
            assert!(
                (b - a).dot(WORLD_UP).abs() < 1e-9,
                "{id} is not level: {}",
                b - a
            );
        }
    }
}

/// Two decks butted edge to edge keep the host's orientation: tops level, and
/// both turned by the roll the first was set down with.
#[test]
fn decks_butted_edge_to_edge_turn_together() {
    let graph = venue();
    let solved = resolve(&graph, catalog());
    let basis = |id: &str| DMat3::from_mat4(solved.pose(id).expect("placed").world);
    assert!(basis("deck_b").abs_diff_eq(basis("deck_a"), 1e-12));

    let bolted = "a deck is bolted to the floor";
    let roll = graph
        .edge("deck_a")
        .and_then(|e| e.mate())
        .expect(bolted)
        .roll;
    let mut unrolled = venue();
    let mut edge = unrolled.edge("deck_a").expect("on the floor").clone();
    edge.mate_mut().expect(bolted).roll = 0.0;
    let deck = unrolled.node("deck_a").expect("in the rig").clone();
    unrolled.insert_placed(deck, edge);
    let square = resolve(&unrolled, catalog());
    let turn = basis("deck_a")
        * DMat3::from_mat4(square.pose("deck_a").expect("placed").world).transpose();
    assert!(
        turn.abs_diff_eq(DMat3::from_axis_angle(WORLD_UP, roll), 1e-9)
            || turn.abs_diff_eq(DMat3::from_axis_angle(WORLD_UP, -roll), 1e-9),
        "the roll is not a turn of {roll} rad about up: {turn:?}"
    );
}

/// An array of `count` stands its members evenly over `span`, centred on its
/// anchor and turned the same way, and the members — not the anchor — are the
/// things in the room.
#[test]
fn an_array_spreads_its_members_evenly_about_its_anchor() {
    let graph = venue();
    let solved = resolve(&graph, catalog());
    let params = &graph.node("wall").expect("in the rig").params;
    let (count, span) = (params.get("count", 0.0) as u32, params.get("span", 0.0));
    let anchor = solved.pose("wall").expect("placed");
    assert!(
        !anchor.is_set_piece(),
        "the anchor is a seat, not a speaker"
    );

    let members: Vec<_> = solved
        .poses()
        .filter(|p| p.parent.as_deref() == Some("wall"))
        .collect();
    assert_eq!(members.len(), count as usize);
    let at = |i: usize| members[i].world.w_axis.truncate();
    let step = at(1) - at(0);
    assert!((step.length() - span / f64::from(count - 1)).abs() < 1e-9);
    for (i, member) in members.iter().enumerate() {
        assert_eq!(member.array_index, Some(i as u32));
        assert!(member.is_set_piece());
        assert!(DMat3::from_mat4(member.world).abs_diff_eq(DMat3::from_mat4(anchor.world), 1e-12));
        if i > 0 {
            assert!(
                (at(i) - at(i - 1)).abs_diff_eq(step, 1e-9),
                "member {i} is out of step"
            );
        }
    }
    let middle = members
        .iter()
        .map(|m| m.world.w_axis.truncate())
        .sum::<DVec3>()
        / f64::from(count);
    assert!(middle.abs_diff_eq(anchor.world.w_axis.truncate(), 1e-9));
}

/// The far-end check reports the gap it measures between the two ends, and the
/// open ends the solve reports are exactly the self-mating sockets no joint and
/// no check accounts for — the post's free top among them.
#[test]
fn the_solve_measures_the_far_end_and_reports_every_open_end() {
    let graph = venue();
    let solved = resolve(&graph, catalog());

    let [check] = solved.constraints() else {
        panic!("one far-end check: {:?}", solved.constraints());
    };
    let gap = world_socket(&solved, &graph, &check.node, &check.my_socket).distance(world_socket(
        &solved,
        &graph,
        &check.target_node,
        &check.target_socket,
    ));
    assert!(gap > CONSTRAINT_TOLERANCE_M);
    match check.status {
        ConstraintStatus::Violated { gap_m } => assert!((gap_m - gap).abs() < 1e-9),
        other => panic!("a run {gap} m from its target is {other:?}"),
    }

    let mut claimed: BTreeSet<(String, String)> = BTreeSet::new();
    for (node, edge) in graph.relations() {
        let mate = edge.mate().expect("every node of this rig is bolted");
        claimed.insert((node.id.clone(), mate.my_socket.clone()));
        claimed.insert((edge.parent.clone(), mate.their_socket.clone()));
    }
    claimed.insert((check.node.clone(), check.my_socket.clone()));
    claimed.insert((check.target_node.clone(), check.target_socket.clone()));
    let open: BTreeSet<(String, String)> = graph
        .nodes()
        .filter(|node| node.kind != NodeKind::Array)
        .flat_map(|node| {
            sockets_of(catalog(), node)
                .into_iter()
                .filter(|s| s.socket_type.polarity() == Polarity::Neutral)
                .map(|s| (node.id.clone(), s.name))
                .collect::<Vec<_>>()
        })
        .filter(|end| !claimed.contains(end))
        .collect();
    let reported: BTreeSet<(String, String)> = solved
        .dangling()
        .iter()
        .map(|d| (d.node.clone(), d.socket.clone()))
        .collect();
    assert_eq!(reported, open);
    assert!(reported.contains(&("post".to_string(), "end_b".to_string())));
}

/// A head on the underside of a flown stick points at the floor.
///
/// `face_-y` is the piece's underside wherever the piece ended up, so a row hung there beams
/// straight down whether the stick stands on a deck or hangs from the grid.
/// Read in world terms — data space `-Z` — rather than as a face name, because
/// naming the face is the very thing that was wrong when a flown piece came out
/// upside down.
#[test]
fn a_head_under_a_flown_stick_beams_down() {
    let solved = resolve(&venue(), catalog());
    let beam = |id: &str| {
        let (_, basis) = solved
            .pose(id)
            .unwrap_or_else(|| panic!("{id} is in the room"))
            .data_basis();
        basis * glam::DVec3::NEG_Z
    };
    assert!(
        beam("under_truss").abs_diff_eq(glam::DVec3::NEG_Z, 1e-9),
        "a head on the underside of a flown stick beams {:?}, not straight down",
        beam("under_truss")
    );
    // And the flown stick itself kept its own up: not asserted through the
    // fixture, because a beam that happened to be right off an upside-down
    // truss would be two errors cancelling.
    let (_, truss) = solved.pose("flown_truss").unwrap().data_basis();
    assert!(
        (truss * glam::DVec3::Z).dot(glam::DVec3::Z) > 0.999,
        "the flown stick was turned over: up is {:?}",
        truss * glam::DVec3::Z
    );
}

/// A light hangs *off* what it is clamped to, never through it.
///
/// The clamp is the top of the housing, so the point that lands on the host
/// plane is the top of the housing, and the body is entirely on the free side
/// of it — upward off a floor, downward off a grid, and the pose origin (the
/// pivot the head turns about) a standoff away from the plane in each case.
/// Mating by the origin instead put 60% of every yoke inside its truss.
#[test]
fn a_fixture_hangs_off_its_host_by_its_housing() {
    let standoff = standoff();
    assert!(
        standoff > 0.05,
        "a stated half-metre moving head has a housing: {standoff}"
    );
    let solved = resolve(&venue(), catalog());
    let pose = |id: &str| {
        solved
            .poses()
            .find(|p| p.node == id)
            .unwrap_or_else(|| panic!("{id} is placed"))
            .world
    };

    // The floor light: no trim, so the plane is the floor itself.
    let up = pose("uplight");
    let clamp = up * glam::DVec4::new(0.0, standoff, 0.0, 1.0);
    assert!(
        clamp.y.abs() < 1e-9,
        "the clamp is on the floor it was seated on: {}",
        clamp.y
    );
    assert!(
        (up.w_axis.y - standoff).abs() < 1e-9,
        "the pivot stands a housing above it: {}",
        up.w_axis.y
    );

    // The flown light: same relation, the other way up, and the beam with it.
    let flown = pose("flown");
    let clamp = flown * glam::DVec4::new(0.0, standoff, 0.0, 1.0);
    assert!(
        (clamp.y - (flown.w_axis.y + standoff)).abs() < 1e-9,
        "the clamp is a housing above the pivot, which hangs below it"
    );
    let beam = flown * glam::DVec4::new(0.0, -1.0, 0.0, 0.0);
    assert!(beam.y < -0.99, "a flown light still fires down: {}", beam.y);
}

/// A light nothing is known about still hangs where it was hung: it has no
/// housing to measure, so it hangs by its own origin.
#[test]
fn a_light_without_a_definition_still_hangs() {
    let mut graph = venue();
    let unknown = Node {
        catalog_ref: None,
        ..node(
            "unknown",
            NodeKind::Fixture,
            "",
            &[("u", -1.0), ("v", 3.0), ("trim", 6.5)],
        )
    };
    graph.insert(unknown);
    graph
        .attach(
            "unknown",
            Edge::mated("venue", FIXTURE_CLAMP_SOCKET, RIG_SOCKET, 0.0),
            catalog(),
        )
        .expect("a light with no definition can be hung");
    let solved = resolve(&graph, catalog());
    let at = |id: &str| {
        let pose = solved.poses().find(|pose| pose.node == id);
        pose.unwrap_or_else(|| panic!("{id} is placed")).world
    };
    // `flown` hangs from the same spot, a housing lower.
    let offset = at("unknown").w_axis - at("flown").w_axis;
    assert!(
        (offset.truncate() - DVec3::Y * standoff()).length() < 1e-9,
        "it hangs by its origin from the point it was clamped to: {offset}"
    );
}

/// This room's tile map at `cell_m`.
fn tiles(cell_m: f64) -> String {
    TileMap {
        cell_m,
        ..TileMap::default()
    }
    .draw(&resolve(&venue(), catalog()), catalog().0.catalog())
}

/// The map below its three header lines, the blank and the two ruler lines,
/// with each row's ruler label cut off the front.
fn drawn(map: &str) -> Vec<String> {
    map.lines()
        .skip(6)
        .map(|line| {
            line.trim_start_matches(|c: char| {
                c == ' ' || c == '-' || c == '.' || c.is_ascii_digit()
            })
            .to_string()
        })
        .collect()
}

#[test]
fn the_tile_map_is_byte_stable() {
    for cell_m in [0.5, 1.0] {
        assert_eq!(tiles(cell_m), tiles(cell_m));
    }
}

/// Everything in the room is on the map, at the default cell and a coarse
/// one, and every glyph the map draws is one its legend names.
#[test]
fn the_map_draws_everything_in_the_room_and_names_what_it_draws() {
    for cell_m in [0.5, 1.0] {
        let map = tiles(cell_m);
        let legend = map.lines().nth(2).expect("a legend line");
        let glyphs: BTreeSet<char> = drawn(&map).concat().chars().filter(|c| *c != ' ').collect();
        for glyph in &glyphs {
            assert!(
                legend.contains(*glyph),
                "{glyph} is drawn but not named:\n{map}"
            );
        }
        // Decks, standing truss, the corner block, the lights and the speakers.
        for glyph in ['\u{2593}', 'T', '\u{256c}', '\u{b7}', 'S'] {
            assert!(glyphs.contains(&glyph), "no {glyph} on the map:\n{map}");
        }
        assert!(
            glyphs.contains(&'\u{2550}') || glyphs.contains(&'\u{2551}'),
            "no truss lying down on the map:\n{map}"
        );
    }
}

/// A light is drawn over the truss it hangs from, not hidden under it: the
/// head under the middle of the flown stick shows in the middle of its run.
#[test]
fn a_light_is_drawn_over_the_truss_it_hangs_from() {
    let map = tiles(0.5);
    assert!(
        drawn(&map)
            .iter()
            .any(|row| row.contains("\u{2550}\u{b7}\u{2550}")),
        "the head under the flown stick is not drawn on it:\n{map}"
    );
}

/// A room holding a light that stays put and a 2 m stick on the floor at
/// `(u, v)`, drawn at the default half-metre cell, and where the stick is in
/// data space.
fn mark_and_stick(u: f64, v: f64) -> (String, DVec3) {
    let mut graph = VenueGraph::new(Node {
        id: "venue".into(),
        kind: NodeKind::Venue,
        catalog_ref: None,
        label: None,
        params: Params::default(),
    });
    let mut place = |node: Node, socket: &str| {
        let id = node.id.clone();
        graph.insert(node);
        graph
            .attach(
                &id,
                Edge::mated("venue", socket, FLOOR_SOCKET, 0.0),
                catalog(),
            )
            .unwrap_or_else(|e| panic!("{id}: {e}"));
    };
    place(
        node(
            "mark",
            NodeKind::Fixture,
            "fixture:mark",
            &[("u", -6.0), ("v", 0.0)],
        ),
        FIXTURE_CLAMP_SOCKET,
    );
    place(
        node(
            "stick",
            NodeKind::Run,
            "truss/straight",
            &[("u", u), ("v", v), ("span", 2.0)],
        ),
        "seat",
    );
    let solved = resolve(&graph, catalog());
    let (at, _) = solved.pose("stick").expect("placed").data_pose();
    (
        TileMap::default().draw(&solved, catalog().0.catalog()),
        DVec3::from_array(at),
    )
}

/// `(row, column)` of the first `glyph` below the legend, which names it too.
fn cell_of(map: &str, glyph: char) -> (i64, i64) {
    map.lines()
        .enumerate()
        .skip(6)
        .find_map(|(row, line)| {
            let column = line.chars().position(|c| c == glyph)?;
            Some((row as i64, column as i64))
        })
        .unwrap_or_else(|| panic!("{glyph} is not on the map:\n{map}"))
}

/// The stick's cell less the light's: the map is sized to its contents, so a
/// piece that moves also moves the frame around it, and only the separation
/// between two things in the room is the rig's own geometry.
fn separation(map: &str) -> (i64, i64) {
    let (stick, mark) = (cell_of(map, '\u{2550}'), cell_of(map, '\u{b7}'));
    (stick.0 - mark.0, stick.1 - mark.1)
}

/// Half-metre cells means a metre is two cells — the property that makes a
/// diff localisable, measured by moving a piece rather than restated as a
/// constant. Columns run `+x` to `-x`: the house's view, stage right on the
/// left.
///
/// The stick stands a quarter cell off the lattice in both, so float noise in
/// the solve cannot choose its cell.
#[test]
fn a_metre_stage_right_is_two_cells_left() {
    let (before, at) = mark_and_stick(0.25, 0.25);
    let (after, moved) = mark_and_stick(1.25, 0.25);
    assert!(
        (moved.x - at.x - 1.0).abs() < 1e-9,
        "u runs stage right on the floor"
    );
    assert_eq!(separation(&after).1 - separation(&before).1, -2);
}

/// Rows run `+y` to `-y`: upstage at the top, the house at the bottom.
#[test]
fn a_metre_upstage_is_two_rows_up() {
    let (before, at) = mark_and_stick(0.25, 0.25);
    let (after, moved) = mark_and_stick(0.25, 1.25);
    let upstage = moved.y - at.y;
    assert!(
        (upstage.abs() - 1.0).abs() < 1e-9,
        "v moved the stick {upstage} m"
    );
    assert_eq!(
        separation(&after).0 - separation(&before).0,
        -2 * upstage.round() as i64
    );
}

/// A venue's own models are known by the shape of their refs, because their
/// bytes are not the solver's to read. Everything else that is not in the
/// catalog is reported, as itself and once.
#[test]
fn only_a_ref_that_names_nothing_is_reported_unknown() {
    let hash = "a".repeat(64);
    let model = format!("glb:{hash}");
    let group = format!("mvr:{hash}/b8418183-c17d-806b-aa33-4126dd742ac1");
    let object = format!("mvr:{hash}/57d0d4eb-836f-8c62-b641-d22f6c2f7b21");
    let no_object = format!("mvr:{hash}");
    let empty_object = format!("mvr:{hash}/");
    let nothing = [
        ("dropped", "stage_lab/truss_q30_1.22m.glb"),
        ("no_hash", "glb:deck"),
        ("no_archive", "mvr:scene/object"),
        ("no_object", &no_object),
        ("empty_object", &empty_object),
    ];

    let mut graph = VenueGraph::new(Node {
        catalog_ref: None,
        ..node("venue", NodeKind::Venue, "", &[])
    });
    let free = |at| Edge::free(at, LocalTransform::IDENTITY);
    for (id, parent, stored) in [
        ("piece", "venue", "truss/straight"),
        ("model", "venue", &model),
        ("group", "venue", &group),
        ("object", "group", &object),
    ]
    .into_iter()
    .chain(nothing.map(|(id, stored)| (id, "venue", stored)))
    {
        graph.insert_placed(node(id, NodeKind::Piece, stored, &[]), free(parent));
    }

    let solved = resolve(&graph, catalog());
    let mut warned: Vec<(&str, Warning)> = solved
        .warnings()
        .iter()
        .map(|w| (w.node.as_str(), w.warning.clone()))
        .collect();
    warned.sort_by_key(|(id, _)| *id);
    let mut expected =
        nothing.map(|(id, stored)| (id, Warning::UnknownCatalogRef(stored.to_string())));
    expected.sort_by_key(|(id, _)| *id);
    assert_eq!(warned, expected);
    for (id, _) in nothing {
        assert!(solved.pose(id).is_some(), "{id} keeps a place");
    }
}

#[test]
fn the_map_distinguishes_venue_models_from_missing_pieces() {
    let model = format!("glb:{}", "a".repeat(64));
    for (asset, name) in [
        (model.as_str(), "venue model"),
        ("missing/piece", "unknown piece"),
        ("assembly/dj_booth", "DJ booth"),
    ] {
        let mut graph = VenueGraph::new(Node {
            catalog_ref: None,
            ..node("venue", NodeKind::Venue, "", &[])
        });
        graph.insert_placed(
            node("piece", NodeKind::Piece, asset, &[]),
            Edge::free("venue", LocalTransform::IDENTITY),
        );
        let map = TileMap::default().draw(&resolve(&graph, catalog()), catalog().0.catalog());
        let legend = map.lines().nth(2).unwrap();
        assert!(legend.contains(name), "{asset} missing from legend:\n{map}");
        assert_eq!(drawn(&map).concat().contains('?'), name == "unknown piece");
    }
}
