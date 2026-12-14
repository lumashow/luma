//! What a drag-snap promises, over four synthetic pieces whose sockets are
//! written out by hand: no GLB is loaded, so the math under test is the only
//! thing that can fail.

use std::collections::HashMap;
use std::sync::OnceLock;

use glam::{DMat4, DQuat, DVec3};
use luma_scene::snap::{
    solve_snap, ScenePiece, SnapInput, SnapResult, SnapSurface, ATTACH_THRESHOLD,
};
use luma_scene::sockets::{ResolvedSocket, SocketMode, SocketType};

const TOL: f64 = 1e-9;

type Table = HashMap<String, Vec<ResolvedSocket>>;

fn socket(
    name: &str,
    socket_type: SocketType,
    position: DVec3,
    normal: DVec3,
    tangent: DVec3,
    mode: SocketMode,
    outward: DVec3,
) -> ResolvedSocket {
    ResolvedSocket {
        name: name.to_string(),
        socket_type,
        position,
        normal,
        tangent,
        mode,
        outward,
        roll: socket_type.roll(),
    }
}

/// Four pieces, as `resolve_socket` would hand them over.
fn table() -> &'static Table {
    static TABLE: OnceLock<Table> = OnceLock::new();
    TABLE.get_or_init(|| {
        use SocketMode::{Edge, Face};
        use SocketType::*;
        let (x, z, up, down) = (DVec3::X, DVec3::Z, DVec3::Y, DVec3::NEG_Y);
        let s = std::f64::consts::FRAC_1_SQRT_2;
        let edge = |name: &str, at: DVec3, tangent: DVec3, outward: DVec3| {
            socket(name, FloorEdge, at, up, tangent, Edge, outward)
        };
        let corner = |name: &str, at: DVec3, outward: DVec3| {
            socket(name, FloorCorner, at, up, x, Face, outward)
        };
        // A 1 x 1 x 0.6 m deck, pivot on its bottom face. No `floor_top`
        // socket: equipment lands where the pointer hits the top.
        let deck = vec![
            socket("grab", Grab, DVec3::new(0.0, 0.3, 0.0), up, x, Face, up),
            socket("bottom", BottomMount, DVec3::ZERO, down, x, Face, down),
            edge("edge_front", DVec3::new(0.0, 0.6, 0.5), x, z),
            edge("edge_back", DVec3::new(0.0, 0.6, -0.5), x, -z),
            edge("edge_left", DVec3::new(-0.5, 0.6, 0.0), z, -x),
            edge("edge_right", DVec3::new(0.5, 0.6, 0.0), z, x),
            corner(
                "corner_fl",
                DVec3::new(-0.35, 0.6, 0.35),
                DVec3::new(-s, 0.0, s),
            ),
            corner(
                "corner_fr",
                DVec3::new(0.35, 0.6, 0.35),
                DVec3::new(s, 0.0, s),
            ),
        ];
        // A 1.22 m straight truss along X, centred on its origin.
        let truss = vec![
            socket("grab", Grab, DVec3::ZERO, up, x, Face, up),
            socket(
                "end_a",
                TrussEnd,
                DVec3::new(-0.61, 0.0, 0.0),
                -x,
                z,
                Face,
                -x,
            ),
            socket("end_b", TrussEnd, DVec3::new(0.61, 0.0, 0.0), x, z, Face, x),
        ];
        // A 1 m speaker stand, centred: top +0.5, base -0.5.
        let stand = vec![
            socket("grab", Grab, DVec3::ZERO, up, x, Face, up),
            socket("top", StandTop, DVec3::new(0.0, 0.5, 0.0), up, x, Face, up),
            socket(
                "base",
                StandBottom,
                DVec3::new(0.0, -0.5, 0.0),
                down,
                x,
                Face,
                down,
            ),
        ];
        // A 0.4 m speaker, mounted by its bottom face.
        let speaker = vec![
            socket("grab", Grab, DVec3::ZERO, up, x, Face, up),
            socket(
                "mount",
                SpeakerMount,
                DVec3::new(0.0, -0.2, 0.0),
                down,
                x,
                Face,
                down,
            ),
        ];
        HashMap::from([
            ("deck".to_string(), deck),
            ("truss".to_string(), truss),
            ("stand".to_string(), stand),
            ("speaker".to_string(), speaker),
        ])
    })
}

fn local(mesh: &str, name: &str) -> &'static ResolvedSocket {
    table()[mesh]
        .iter()
        .find(|s| s.name == name)
        .unwrap_or_else(|| panic!("{mesh} has no {name}"))
}

fn piece(id: &str, mesh: &str, world: DMat4) -> ScenePiece {
    ScenePiece {
        id: id.into(),
        mesh_path: mesh.into(),
        world_matrix: world,
    }
}

struct Ask<'a> {
    held: &'a str,
    cursor: DVec3,
    pieces: &'a [ScenePiece],
    current: Option<DQuat>,
    exclude: Option<&'a str>,
    shift: bool,
    surface: Option<&'a SnapSurface>,
}

impl<'a> Ask<'a> {
    fn new(held: &'a str, cursor: DVec3, pieces: &'a [ScenePiece]) -> Self {
        Ask {
            held,
            cursor,
            pieces,
            current: None,
            exclude: None,
            shift: false,
            surface: None,
        }
    }

    fn solve(&self) -> SnapResult {
        solve_snap(&SnapInput {
            held_mesh_path: self.held,
            cursor_world: self.cursor,
            current_quaternion: self.current,
            pieces: self.pieces,
            exclude_id: self.exclude,
            shift_held: self.shift,
            surface: self.surface,
            aim: None,
            lookup_sockets: table(),
        })
    }
}

fn pose(result: &SnapResult) -> DMat4 {
    DMat4::from_rotation_translation(result.quaternion, result.position)
}

/// `(position, normal)` of a socket of `mesh` on a piece posed at `world`.
fn placed(world: DMat4, mesh: &str, name: &str) -> (DVec3, DVec3) {
    let s = local(mesh, name);
    (
        world.transform_point3(s.position),
        world.transform_vector3(s.normal).normalize(),
    )
}

fn yaw(degrees: f64) -> DMat4 {
    DMat4::from_rotation_y(degrees.to_radians())
}

/// The four joints the pieces exist for: `(held, its socket, host, the
/// host's socket)`.
const JOINTS: [(&str, &str, &str, &str); 4] = [
    ("deck", "edge_front", "deck", "edge_back"),
    ("truss", "end_a", "truss", "end_b"),
    ("truss", "end_a", "deck", "corner_fl"),
    ("speaker", "mount", "stand", "top"),
];

/// Where a host can stand: anywhere, turned any way about up, on something.
fn host_frames() -> Vec<DMat4> {
    let mut frames = vec![
        DMat4::IDENTITY,
        DMat4::from_translation(DVec3::new(2.0, 0.0, -1.5)),
        yaw(90.0),
        yaw(180.0),
        yaw(270.0),
        DMat4::from_translation(DVec3::new(-0.7, 0.0, 0.3)) * yaw(37.0),
        DMat4::from_translation(DVec3::new(2.0, 0.25, -0.5)) * yaw(45.0),
    ];
    // And a few nobody chose.
    let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 11) as f64 / (1u64 << 53) as f64
    };
    for _ in 0..8 {
        let at = DVec3::new(next() * 20.0 - 10.0, next() * 3.0, next() * 20.0 - 10.0);
        frames.push(DMat4::from_translation(at) * yaw(next() * 360.0));
    }
    frames
}

/// Moving and turning the host and the pointer together moves and turns the
/// answer with them, and changes nothing else: which sockets mate, the score
/// and the held piece's pose relative to its host.
#[test]
fn a_snap_is_the_same_wherever_the_rig_stands() {
    for (held, _, host, host_socket) in JOINTS {
        let at_origin = {
            let pieces = [piece("h1", host, DMat4::IDENTITY)];
            Ask::new(held, local(host, host_socket).position, &pieces).solve()
        };
        for frame in host_frames() {
            let pieces = [piece("h1", host, frame)];
            let cursor = frame.transform_point3(local(host, host_socket).position);
            let moved = Ask::new(held, cursor, &pieces).solve();
            assert_eq!(moved.matched, at_origin.matched, "{held} on {host_socket}");
            assert_eq!(moved.parent_id, at_origin.parent_id);
            assert!((moved.score - at_origin.score).abs() < TOL);
            assert!(
                pose(&moved).abs_diff_eq(frame * pose(&at_origin), TOL),
                "{held} on {host_socket} at {frame:?} came out somewhere else relative to its host"
            );
        }
    }
}

/// The pointer on a host socket snaps the held socket onto it: same point, and
/// the two normals opposed for a face joint or shared for an edge joint, with
/// the score saying it is exact.
#[test]
fn a_snap_lands_the_held_socket_on_the_host_socket() {
    let frame = DMat4::from_translation(DVec3::new(-0.7, 0.4, 0.3)) * yaw(37.0);
    for (held, held_socket, host, host_socket) in JOINTS {
        let pieces = [piece("h1", host, frame)];
        let (host_at, host_normal) = placed(frame, host, host_socket);
        let result = Ask::new(held, host_at, &pieces).solve();
        let matched = result.matched.as_ref().expect("snapped");
        assert_eq!(
            (matched.held_socket.as_str(), matched.host_socket.as_str()),
            (held_socket, host_socket)
        );
        assert_eq!(result.parent_id.as_deref(), Some("h1"));
        assert!(result.score.abs() < 1e-6, "{held}: score {}", result.score);

        let (at, normal) = placed(pose(&result), held, held_socket);
        assert!(
            at.abs_diff_eq(host_at, TOL),
            "{held}: {at} is not on {host_at}"
        );
        let facing = match local(held, held_socket).mode {
            SocketMode::Edge => 1.0,
            SocketMode::Face | SocketMode::Upright => -1.0,
        };
        assert!(
            (normal.dot(host_normal) - facing).abs() < TOL,
            "{held} on {host_socket}: normals {normal} and {host_normal}"
        );
    }
}

/// The joints, in the words a builder would use for them.
#[test]
fn each_joint_puts_the_piece_where_a_builder_expects() {
    let frame = DMat4::from_translation(DVec3::new(-0.7, 0.4, 0.3)) * yaw(37.0);
    let turn = |v: DVec3| frame.transform_vector3(v);
    let snap = |held: &str, host: &str, host_socket: &str| {
        let pieces = [piece("h1", host, frame)];
        let result = Ask::new(held, placed(frame, host, host_socket).0, &pieces).solve();
        pose(&result)
    };

    // A deck butted to another's back edge sits behind it, flush: tops level,
    // turned the same way, one deck's depth further back and not on top of it.
    let behind = snap("deck", "deck", "edge_back");
    assert!(
        behind.abs_diff_eq(
            frame * DMat4::from_translation(DVec3::new(0.0, 0.0, -1.0)),
            TOL
        ),
        "the second deck is not flush behind the first"
    );

    // A truss bolted to another's end carries the line straight on, the
    // right way up.
    let on = snap("truss", "truss", "end_b");
    assert!(
        on.abs_diff_eq(
            frame * DMat4::from_translation(DVec3::new(1.22, 0.0, 0.0)),
            TOL
        ),
        "the second truss does not continue the first"
    );

    // A truss on a deck corner stands straight up from it.
    let tower = snap("truss", "deck", "corner_fl");
    let (foot, _) = placed(tower, "truss", "end_a");
    let (head, _) = placed(tower, "truss", "end_b");
    assert!(
        (head - foot).abs_diff_eq(turn(DVec3::Y) * 1.22, TOL),
        "the truss does not stand up from the corner: {}",
        head - foot
    );

    // A speaker on a stand stands on it, upright.
    let speaker = snap("speaker", "stand", "top");
    assert!(speaker
        .transform_vector3(DVec3::Y)
        .abs_diff_eq(turn(DVec3::Y), TOL));
    assert!(speaker.w_axis.y > placed(frame, "stand", "top").0.y);
}

/// A host socket takes hold inside [`ATTACH_THRESHOLD`] of the pointer and not
/// outside it.
#[test]
fn a_socket_takes_hold_only_inside_the_attach_radius() {
    let pieces = [piece("d1", "deck", DMat4::IDENTITY)];
    let (corner, _) = placed(DMat4::IDENTITY, "deck", "corner_fl");
    // Out from the corner, away from every other socket on the deck.
    let away = |reach: f64| Ask::new("truss", corner + DVec3::Z * reach, &pieces).solve();

    let inside = away(ATTACH_THRESHOLD - 1e-4);
    assert_eq!(inside.parent_id.as_deref(), Some("d1"));
    assert_eq!(inside.matched.expect("snapped").host_socket, "corner_fl");
    assert!(inside.score <= ATTACH_THRESHOLD);

    let outside = away(ATTACH_THRESHOLD + 1e-4);
    assert_eq!(outside.parent_id, None);
    assert!(
        outside.matched.is_none(),
        "a truss has nothing to stand on the ground by"
    );
    assert!(outside.score.is_infinite());
}

/// Free placement: the piece hangs from the pointer by its grab, turned the
/// way the operator left it, with no parent.
fn assert_free(result: &SnapResult, cursor: DVec3, turned: DQuat) {
    assert_eq!(result.parent_id, None);
    assert!(result.matched.is_none());
    assert!(result.score.is_infinite());
    assert!(result.quaternion.abs_diff_eq(turned, TOL));
    assert!(
        result.position.abs_diff_eq(cursor, TOL),
        "the grab is at the pointer"
    );
}

/// Shift is the operator saying "not there": even a perfect joint under the
/// pointer is ignored.
#[test]
fn shift_places_the_piece_freely_even_on_a_perfect_joint() {
    let pieces = [piece("s1", "stand", DMat4::IDENTITY)];
    let top = placed(DMat4::IDENTITY, "stand", "top").0;
    let mut ask = Ask::new("speaker", top, &pieces);
    ask.shift = true;
    assert_free(&ask.solve(), top, DQuat::IDENTITY);

    let turned = DQuat::from_rotation_y(std::f64::consts::FRAC_PI_2);
    ask.current = Some(turned);
    assert_free(&ask.solve(), top, turned);
}

#[test]
fn a_piece_never_snaps_to_itself() {
    let pieces = [piece("t1", "truss", DMat4::IDENTITY)];
    let end = placed(DMat4::IDENTITY, "truss", "end_b").0;
    let mut ask = Ask::new("truss", end, &pieces);
    assert_eq!(ask.solve().parent_id.as_deref(), Some("t1"));
    ask.exclude = Some("t1");
    assert_free(&ask.solve(), end, DQuat::IDENTITY);
}

/// A piece with no sockets, or none that mate what is under the pointer, is
/// placed freely rather than forced onto something.
#[test]
fn a_piece_with_nothing_to_mate_is_placed_freely() {
    let cursor = DVec3::new(1.0, 2.0, 3.0);
    let pieces = [piece("s1", "stand", DMat4::IDENTITY)];
    assert_free(
        &Ask::new("__missing__", cursor, &pieces).solve(),
        cursor,
        DQuat::IDENTITY,
    );

    // A truss end does not mate a stand top.
    let top = placed(DMat4::IDENTITY, "stand", "top").0;
    assert_free(
        &Ask::new("truss", top, &pieces).solve(),
        top,
        DQuat::IDENTITY,
    );
}

/// With nothing in reach, a piece that can stand on the floor stands on it
/// directly under the pointer, upright and parentless — at any distance from
/// the origin, and with the pointer above the floor.
#[test]
fn with_nothing_in_reach_a_piece_stands_on_the_ground_under_the_pointer() {
    let unknown = [piece("x", "__missing__", DMat4::IDENTITY)];
    for (held, foot, cursor) in [
        ("speaker", "mount", DVec3::new(5.0, 0.0, 3.0)),
        ("speaker", "mount", DVec3::new(0.0, 0.6, 0.0)),
        ("speaker", "mount", DVec3::new(1e6, 0.0, -1e6)),
        ("deck", "bottom", DVec3::new(-0.44, 0.02, 2.31)),
    ] {
        let result = Ask::new(held, cursor, &unknown).solve();
        assert_eq!(result.parent_id, None);
        let matched = result.matched.as_ref().expect("on the ground");
        assert_eq!(
            (matched.held_socket.as_str(), matched.host_type),
            (foot, SocketType::Ground)
        );
        let (at, normal) = placed(pose(&result), held, foot);
        let under = DVec3::new(cursor.x, 0.0, cursor.z);
        assert!(at.abs_diff_eq(under, 1e-6), "{held}: {at}");
        assert!(
            normal.abs_diff_eq(DVec3::NEG_Y, TOL),
            "{held} is not upright"
        );
    }
}

fn surface(piece_id: Option<&str>, host: DMat4, point: DVec3, normal: DVec3) -> SnapSurface {
    SnapSurface {
        piece_id: piece_id.map(str::to_string),
        host_matrix: host,
        local_point: point,
        local_normal: normal,
        surface_type: SocketType::FloorTop,
    }
}

/// Over a surface with no socket in reach, the piece lands where the pointer
/// hits it, mounted against its normal — level or not, owned by a piece or
/// not — and keeps the turn the operator gave it about that normal.
#[test]
fn over_a_surface_a_piece_lands_where_the_pointer_hits_it() {
    let frame = DMat4::from_translation(DVec3::new(-0.7, 0.0, 0.3)) * yaw(37.0);
    let tilted = DVec3::new(0.0, 1.0, 1.0).normalize();
    for (owner, host, point, normal, turned) in [
        (
            Some("d1"),
            DMat4::IDENTITY,
            DVec3::new(0.3, 0.6, 0.2),
            DVec3::Y,
            None,
        ),
        (Some("d1"), frame, DVec3::new(0.3, 0.6, 0.2), DVec3::Y, None),
        (
            Some("d1"),
            DMat4::IDENTITY,
            DVec3::new(0.0, 0.6, 0.0),
            tilted,
            None,
        ),
        (
            None,
            DMat4::IDENTITY,
            DVec3::new(0.0, 0.6, 0.0),
            DVec3::Y,
            None,
        ),
        (
            Some("d1"),
            DMat4::IDENTITY,
            DVec3::new(0.2, 0.6, 0.1),
            DVec3::Y,
            Some(DQuat::from_rotation_y(std::f64::consts::FRAC_PI_4)),
        ),
    ] {
        let pieces = [piece("d1", "deck", host)];
        let hit = surface(owner, host, point, normal);
        let at = host.transform_point3(point);
        let mut ask = Ask::new("speaker", at + DVec3::Y * 0.2, &pieces);
        ask.surface = Some(&hit);
        ask.current = turned;
        let result = ask.solve();

        assert_eq!(result.parent_id.as_deref(), owner);
        assert_eq!(
            result.matched.as_ref().expect("on the surface").host_socket,
            "surface"
        );
        let (mount, mount_normal) = placed(pose(&result), "speaker", "mount");
        assert!(mount.abs_diff_eq(at, TOL), "{mount} is not on the hit {at}");
        assert!(mount_normal.abs_diff_eq(-host.transform_vector3(normal), TOL));
        if let Some(turned) = turned {
            let heading = |q: DQuat| q * DVec3::X;
            assert!(
                heading(result.quaternion).abs_diff_eq(heading(turned), TOL),
                "the operator's turn was undone"
            );
        }
    }
}

/// Wherever the pointer is, the answer is a rigid pose with no NaN in it, a
/// discrete snap is never further than the radius it is allowed, and asking
/// twice gives the same answer — including against a host scaled out of true.
#[test]
fn every_answer_is_a_finite_rigid_pose() {
    let mut seed = 0x2545_f491_4f6c_dd1d_u64;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 11) as f64 / (1u64 << 53) as f64
    };
    let squashed = DMat4::from_scale(DVec3::new(2.0, 1.0, 0.5));
    for round in 0..200 {
        let (held, _, host, host_socket) = JOINTS[round % JOINTS.len()];
        let frame = if round % 10 == 0 {
            squashed
        } else {
            DMat4::from_translation(DVec3::new(next() * 4.0 - 2.0, 0.0, next() * 4.0 - 2.0))
                * yaw(next() * 360.0)
        };
        let pieces = [piece("h1", host, frame)];
        let near = placed(frame, host, host_socket).0;
        let cursor = near + DVec3::new(next() - 0.5, next() - 0.5, next() - 0.5) * 2.0;
        let ask = Ask::new(held, cursor, &pieces);
        let result = ask.solve();

        assert!(result.position.is_finite(), "{held} at {cursor}");
        assert!((result.quaternion.length() - 1.0).abs() < 1e-9);
        match &result.matched {
            Some(m) if m.host_id.is_some() => assert!(result.score <= ATTACH_THRESHOLD),
            Some(_) => assert_eq!(result.parent_id, None, "the ground is no parent"),
            None => assert!(result.score.is_infinite()),
        }
        let again = ask.solve();
        assert_eq!(
            (
                again.position,
                again.quaternion,
                again.matched,
                again.score.to_bits()
            ),
            (
                result.position,
                result.quaternion,
                result.matched,
                result.score.to_bits()
            )
        );
    }
}
