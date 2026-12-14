//! What an authored socket means, over the whole anchor vocabulary and boxes
//! chosen to break it: off-centre, flat, and large and lopsided.

use glam::DVec3;
use luma_scene::aabb::DAabb;
use luma_scene::sockets::{
    resolve_anchor, resolve_socket, BboxAnchor, SocketDef, SocketMode, SocketType,
};

const TOL: f64 = 1e-12;

fn boxes() -> [DAabb; 4] {
    [
        DAabb::new(DVec3::splat(-0.5), DVec3::splat(0.5)),
        DAabb::new(DVec3::ZERO, DVec3::new(2.0, 1.0, 0.6)),
        // No height at all: top, bottom and centre are one plane.
        DAabb::new(DVec3::new(-1.0, 0.0, -1.0), DVec3::new(1.0, 0.0, 1.0)),
        DAabb::new(DVec3::new(-10.0, -0.25, 3.0), DVec3::new(50.0, 7.5, 3.125)),
    ]
}

fn words(anchor: BboxAnchor) -> Vec<&'static str> {
    anchor.as_str().split('_').collect()
}

/// An anchor's name is the point it resolves to: `right` is the box's `+X`
/// face, `top` its `+Y`, `front` its `+Z`, and an axis the name does not
/// mention sits at the middle.
#[test]
fn every_anchor_is_the_point_of_the_box_its_name_says() {
    for bbox in boxes() {
        for anchor in BboxAnchor::ALL {
            let words = words(anchor);
            let on = |axis: usize, low: &str, high: &str| {
                if words.contains(&high) {
                    bbox.max[axis]
                } else if words.contains(&low) {
                    bbox.min[axis]
                } else {
                    bbox.center()[axis]
                }
            };
            let want = DVec3::new(
                on(0, "left", "right"),
                on(1, "bottom", "top"),
                on(2, "back", "front"),
            );
            let got = resolve_anchor(anchor, &bbox);
            assert!(
                got.abs_diff_eq(want, TOL),
                "{} of {bbox:?}: {got} is not {want}",
                anchor.as_str()
            );
        }
    }
}

/// The face a one-word anchor names, as the direction out of the box.
fn face_out(anchor: BboxAnchor) -> DVec3 {
    match anchor.as_str() {
        "top" => DVec3::Y,
        "bottom" => DVec3::NEG_Y,
        "front" => DVec3::Z,
        "back" => DVec3::NEG_Z,
        "left" => DVec3::NEG_X,
        "right" => DVec3::X,
        other => panic!("{other} is not a face"),
    }
}

/// Every socket a definition can resolve to sits at its anchor plus its
/// offset, carries a unit normal along what was authored, a unit tangent, and
/// an `outward` that points from the box's middle to the socket.
///
/// An unauthored normal is the face's own outward direction; on an edge it is
/// one of the two faces that meet there. An unauthored tangent lies in the
/// socket's plane.
#[test]
fn a_socket_sits_where_its_definition_says_and_faces_out_of_the_box() {
    let normals = [
        None,
        Some(DVec3::X),
        Some(DVec3::new(3.0, 4.0, 12.0)),
        // Either side of where a derived tangent stops using world up.
        Some(DVec3::new(0.0, 0.995, 0.0999)),
        Some(DVec3::new(0.0, 0.98, 0.15)),
        Some(DVec3::new(0.0, -0.995, 0.0999)),
    ];
    let offsets = [
        None,
        Some(DVec3::new(0.15, 0.02, -0.15)),
        Some(DVec3::new(-100.0, 250.5, 1e-6)),
    ];
    for bbox in boxes() {
        for anchor in BboxAnchor::ALL {
            for normal in normals {
                for offset in offsets {
                    for mode in [SocketMode::Face, SocketMode::Edge] {
                        let mut def = SocketDef::new("s", SocketType::FloorEdge, anchor).mode(mode);
                        def.normal = normal;
                        def.offset = offset;
                        let got = resolve_socket(&def, &bbox);
                        let at = format!("{} {normal:?} {offset:?} in {bbox:?}", anchor.as_str());

                        assert_eq!((got.name.as_str(), got.socket_type), ("s", def.socket_type));
                        assert_eq!(got.mode, mode);
                        assert_eq!(got.roll, def.socket_type.roll(), "{at}");
                        let position = resolve_anchor(anchor, &bbox) + offset.unwrap_or_default();
                        assert!(got.position.abs_diff_eq(position, TOL), "{at}: position");

                        assert!((got.normal.length() - 1.0).abs() < TOL, "{at}: normal");
                        match normal {
                            Some(n) => assert!(got.normal.dot(n.normalize()) > 1.0 - TOL, "{at}"),
                            None => match words(anchor).len() {
                                1 if anchor != BboxAnchor::Center => {
                                    assert_eq!(got.normal, face_out(anchor), "{at}");
                                }
                                2 => assert!(
                                    words(anchor).into_iter().any(|face| got.normal
                                        == face_out(BboxAnchor::from_name(face).expect("a face"))),
                                    "{at}: an edge faces out of a face that meets at it, not {}",
                                    got.normal
                                ),
                                _ => {}
                            },
                        }

                        assert!((got.tangent.length() - 1.0).abs() < 1e-9, "{at}: tangent");
                        assert!(got.tangent.dot(got.normal).abs() < 1e-9, "{at}: tangent");

                        assert!((got.outward.length() - 1.0).abs() < TOL, "{at}: outward");
                        let from_middle = got.position - bbox.center();
                        if from_middle.length() > 1e-3 {
                            assert!(
                                got.outward.dot(from_middle.normalize()) > 1.0 - TOL,
                                "{at}: outward is {} but the socket is {from_middle} from the middle",
                                got.outward
                            );
                        } else {
                            assert_eq!(got.outward, got.normal, "{at}: outward at the middle");
                        }
                    }
                }
            }
        }
    }
}

/// An authored tangent is kept as authored, only made unit: the socket frame
/// squares it against the normal later, in one place.
#[test]
fn an_authored_tangent_is_kept_as_authored() {
    let bbox = boxes()[1];
    for tangent in [DVec3::new(0.0, 7.0, 0.0), DVec3::new(1.0, 0.0, 1.0)] {
        let got = resolve_socket(
            &SocketDef::new("t", SocketType::FloorEdge, BboxAnchor::Front)
                .normal(DVec3::Z)
                .tangent(tangent),
            &bbox,
        );
        assert!(got.tangent.abs_diff_eq(tangent.normalize(), TOL));
    }
}

/// A socket authored with no direction resolves to no direction rather than
/// to NaN, and its `outward` still says which way is out.
#[test]
fn a_zero_normal_resolves_to_zero_not_nan() {
    let got = resolve_socket(
        &SocketDef::new("zero", SocketType::TrussEnd, BboxAnchor::Top).normal(DVec3::ZERO),
        &boxes()[0],
    );
    assert_eq!(got.normal, DVec3::ZERO);
    assert_eq!(got.tangent, DVec3::ZERO);
    assert_eq!(got.outward, DVec3::Y);
}
