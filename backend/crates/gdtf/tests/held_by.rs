//! Something held by a named geometry of a GDTF fixture, against the file's
//! own chain of frames. The fixture is invented here.

use std::io::{Cursor, Write};

use fixture_kinematics::articulation_basis_d;
use glam::{DMat3, DMat4, DVec3, EulerRot};
use luma_fixture::Built;
use luma_gdtf::read;
use luma_scene::definition::{Hold, Imported, LinkError};
use luma_scene::sockets::ResolvedSocket;
use luma_scene::venue::{
    resolve, Attachment, Edge, EdgeError, LocalTransform, Node, NodeKind, NodeSockets,
    ResolvedVenue, VenueGraph, Warning,
};
use luma_scene::{coords, library};
use zip::{write::SimpleFileOptions, ZipWriter};

const YOKE: DVec3 = DVec3::new(0.0, 0.0, -0.1);
const HEAD: DVec3 = DVec3::new(0.0, 0.0, -0.3);
/// Off the middle of the head every way, so no turn leaves it put.
const RAIL: DVec3 = DVec3::new(0.11, -0.07, -0.2);

/// A moving head and a par, each with a rail, as a mode each. `head` and
/// `base` are what else those geometries hold, and `channels` what else the
/// moving head has.
fn fixture(head: &str, base: &str, channels: &str) -> Vec<(Built, Imported)> {
    let at = |p: DVec3| {
        format!(
            "{{1,0,0,{}}}{{0,1,0,{}}}{{0,0,1,{}}}{{0,0,0,1}}",
            p.x, p.y, p.z
        )
    };
    // The rail is a quarter turn about Z from what holds it.
    let rail = format!(
        r#"Position="{{0,-1,0,{}}}{{1,0,0,{}}}{{0,0,1,{}}}{{0,0,0,1}}""#,
        RAIL.x, RAIL.y, RAIL.z
    );
    let channel = |geometry: &str, offset: &str, attribute: &str| {
        format!(
            r#"<DMXChannel DMXBreak="1" Offset="{offset}" Geometry="{geometry}" InitialFunction="{geometry}_{attribute}.{attribute}.{attribute} 1"><LogicalChannel Attribute="{attribute}"><ChannelFunction Name="{attribute} 1" Attribute="{attribute}" DMXFrom="0/1" Default="32768/2" PhysicalFrom="-270" PhysicalTo="270"/></LogicalChannel></DMXChannel>"#
        )
    };
    let xml = format!(
        r#"<GDTF DataVersion="1.2"><FixtureType Name="Probe" Manufacturer="Synthetic" FixtureTypeID="6E1F3A52-6B1B-4C57-9B5C-0D2C6D9B0A01"><Geometries>
<Geometry Name="Base"><Axis Name="Yoke" Position="{}"><Axis Name="Head" Position="{}"><Beam Name="Beam"/><Structure Name="Rail" {rail}/>{head}</Axis></Axis>{base}</Geometry>
<Geometry Name="Can"><Beam Name="Lens"/><Structure Name="Bar" {rail}/></Geometry>
</Geometries><DMXModes>
<DMXMode Name="Mover" Geometry="Base"><DMXChannels>{}{}{channels}</DMXChannels></DMXMode>
<DMXMode Name="Par" Geometry="Can"><DMXChannels>{}</DMXChannels></DMXMode>
</DMXModes></FixtureType></GDTF>"#,
        at(YOKE),
        at(HEAD),
        channel("Yoke", "1,2", "Pan"),
        channel("Head", "3,4", "Tilt"),
        channel("Lens", "1", "Dimmer").replace("32768/2", "0/1"),
    );
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file("description.xml", SimpleFileOptions::default())
        .unwrap();
    zip.write_all(xml.as_bytes()).unwrap();
    let modes = read(&zip.finish().unwrap().into_inner()).unwrap().modes;
    modes
        .into_iter()
        .map(|mode| {
            let head = mode.head.unwrap();
            let imported = Imported {
                base_plate: head.base_plate,
                turned: head.turned,
                models: Vec::new(),
                beams: head.beams,
            };
            (head.built, imported)
        })
        .collect()
}

fn mounts() -> [DMat4; 4] {
    [
        DMat4::IDENTITY,
        DMat4::from_translation(DVec3::new(1.0, 2.0, 6.0)),
        DMat4::from_rotation_x(std::f64::consts::PI),
        DMat4::from_translation(DVec3::new(-3.0, 0.5, 4.0))
            * DMat4::from_euler(EulerRot::XYZ, 0.7, -0.4, 1.1),
    ]
}

/// GDTF's Z-up space as the Y-up one housings are in.
fn three_from_gdtf() -> DMat4 {
    DMat4::from_mat3(DMat3::from_cols(DVec3::X, DVec3::NEG_Z, DVec3::Y))
}

/// The pose that puts the base plate at `mount`, as an import does.
fn hung(mount: DMat4, imported: &Imported) -> DMat4 {
    three_from_gdtf()
        * mount
        * three_from_gdtf().inverse()
        * DMat4::from_translation(-imported.base_plate.as_dvec3())
}

/// A rest aim's turn of the whole pose, as the venue's solve spells it.
fn turn([pan, tilt]: [f32; 2]) -> DMat4 {
    DMat4::from_mat3(coords::swapped_basis(articulation_basis_d(
        f64::from(pan),
        f64::from(tilt),
    )))
}

/// The GDTF frames of the base, yoke, head and rail at Luma's `pan` and `tilt`
/// degrees, the tilt of which turns the other way about GDTF's `X`.
fn chain([pan, tilt]: [f32; 2]) -> [(&'static str, DMat4); 4] {
    let yoke = DMat4::from_translation(YOKE) * DMat4::from_rotation_z(f64::from(pan).to_radians());
    let head = yoke
        * DMat4::from_translation(HEAD)
        * DMat4::from_rotation_x(-f64::from(tilt).to_radians());
    [
        ("Base", DMat4::IDENTITY),
        ("Base.Yoke", yoke),
        ("Base.Yoke.Head", head),
        ("Base.Yoke.Head.Rail", head * rail()),
    ]
}

fn rail() -> DMat4 {
    DMat4::from_translation(RAIL) * DMat4::from_rotation_z(std::f64::consts::FRAC_PI_2)
}

fn same(got: DMat4, want: DMat4, what: &str) {
    assert!(got.abs_diff_eq(want, 2e-5), "{what}: {got} for {want}");
}

/// A child stands where the file's own chain puts it, turned as it says, at
/// rest and wherever the motors are, however the fixture is hung.
#[test]
fn a_child_rides_the_geometry_that_holds_it() {
    let (built, imported) = fixture("", "", "").remove(0);
    let child = DMat4::from_translation(DVec3::new(0.05, 0.2, -0.1))
        * DMat4::from_euler(EulerRot::ZYX, 0.3, 0.9, -0.5);
    for motors in [[0.0, 0.0], [90.0, 0.0], [0.0, 45.0], [-130.0, 100.0]] {
        for (link, frame) in chain(motors) {
            let node = imported.geometry(&built, link).unwrap();
            let held = library::held_by(&built, node, &[motors], [0.0; 2]).as_dmat4();
            for mount in mounts() {
                same(
                    hung(mount, &imported) * held * child,
                    three_from_gdtf() * mount * frame * child,
                    &format!("{link} at {motors:?}"),
                );
            }
        }
    }
}

/// A rest aim turns a moving head's yoke and head and leaves its base on the
/// mount, so what the base holds stays and what the head holds keeps its
/// place on the head the beam leaves.
#[test]
fn a_rest_aim_moves_only_what_the_motors_carry() {
    let (built, imported) = fixture("", "", "").remove(0);
    let [base, head, rail_node] =
        ["Base", "Head", "Rail"].map(|link| imported.geometry(&built, link).unwrap());
    let (motors, aim) = ([40.0, 25.0], [0.3, 0.5]);
    for mount in mounts() {
        let at = |node, aim| {
            hung(mount, &imported)
                * turn(aim)
                * library::held_by(&built, node, &[motors], aim).as_dmat4()
        };
        same(at(base, aim), at(base, [0.0; 2]), "the base");
        same(at(rail_node, aim), at(head, aim) * rail(), "the rail");
        let beam = -at(head, aim).z_axis.truncate();
        let unaimed = hung(DMat4::IDENTITY, &imported)
            * library::held_by(&built, head, &[motors], [0.0; 2]).as_dmat4();
        let want = hung(mount, &imported)
            .transform_vector3(turn(aim).transform_vector3(-unaimed.z_axis.truncate()));
        assert!(beam.distance(want) < 2e-3, "{beam} for {want}");
    }
}

/// With no motors to take the aim, the whole light turns and takes what it
/// holds along.
#[test]
fn an_aimed_fixed_light_takes_its_children_along() {
    let (built, imported) = fixture("", "", "").remove(1);
    let bar = imported.geometry(&built, "Can.Bar").unwrap();
    let aim = [0.3, 0.5];
    let held = library::held_by(&built, bar, &[], aim).as_dmat4();
    same(held, three_from_gdtf() * rail(), "the bar");
}

#[test]
fn a_link_must_name_exactly_one_geometry_of_the_mode() {
    let modes = fixture(
        r#"<Structure Name="Clip"/><Structure Name="Twin"/><Structure Name="Twin"/><Structure Name="v1.2"/>"#,
        r#"<Structure Name="Clip"/><Structure Name=""/>"#,
        "",
    );
    let (built, imported) = &modes[0];
    let named = |link| {
        imported
            .geometry(built, link)
            .map(|node| built.nodes[node].name.as_str())
    };
    for (link, name) in [
        ("Base", "Base"),
        ("Head", "Head"),
        ("Base.Yoke.Head", "Head"),
        ("Base.Yoke.Head.v1.2", "v1.2"),
    ] {
        assert_eq!(named(link), Ok(name), "{link:?}");
    }
    // The path tells apart what the name alone does not.
    assert_eq!(named("Clip"), Err(LinkError::Ambiguous));
    let [low, high] =
        ["Base.Yoke.Head.Clip", "Base.Clip"].map(|link| imported.geometry(built, link).unwrap());
    assert_ne!(low, high);
    assert_eq!(named("Base.Yoke.Head.Twin"), Err(LinkError::Ambiguous));
    for link in [
        "",
        ".",
        "Base.",
        ".Head",
        "Base.Head",
        "Yoke.Head",
        "head",
        "Nope",
        // Luma's own root, and a geometry only the other mode has.
        "fixture",
        "fixture.Base",
        "Can",
        "Can.Bar",
    ] {
        assert_eq!(named(link), Err(LinkError::Unknown), "{link:?}");
    }
}

/// Fixtures by their place in [`fixture`]'s modes.
struct Rig(Vec<(Built, Imported)>);

impl NodeSockets for Rig {
    fn sockets(&self, _: &Node) -> Vec<ResolvedSocket> {
        Vec::new()
    }

    fn geometry(&self, node: &Node, link: &str) -> Hold {
        let mode = node.catalog_ref.as_deref().and_then(|at| at.parse().ok());
        let aim = ["pan", "tilt"].map(|key| node.params.get(key, 0.0) as f32);
        mode.map_or(Hold::UNREAD, |mode: usize| {
            let (built, imported) = &self.0[mode];
            imported.hold(built, link, aim)
        })
    }
}

fn node(id: &str, kind: NodeKind, mode: Option<&str>) -> Node {
    Node {
        id: id.into(),
        kind,
        catalog_ref: mode.map(str::to_owned),
        label: None,
        params: Default::default(),
    }
}

fn on(parent: &str, link: &str, at: DMat4) -> Edge {
    Edge {
        parent: parent.into(),
        sibling_order: None,
        attachment: Attachment::Free {
            at: LocalTransform::from_matrix(at).unwrap(),
            geometry: Some(link.into()),
        },
    }
}

/// A light of `mode` hung at `mount` and aimed, with nothing on it.
fn room(rig: &Rig, mode: usize, mount: DMat4, aim: [f64; 2]) -> VenueGraph {
    let mut graph = VenueGraph::new(node("room", NodeKind::Venue, None));
    let mut light = node("light", NodeKind::Fixture, Some(&mode.to_string()));
    light.params.set("pan", aim[0]);
    light.params.set("tilt", aim[1]);
    graph.insert(light);
    let at = LocalTransform::from_matrix(hung(mount, &rig.0[mode].1)).unwrap();
    graph.attach("light", Edge::free("room", at), rig).unwrap();
    graph
}

fn warnings(solved: &ResolvedVenue) -> Vec<(&str, Warning)> {
    let all = solved.warnings().iter();
    all.map(|w| (w.node.as_str(), w.warning.clone())).collect()
}

/// The solve stands a child where the file's own chain has the part it is on,
/// and knows which children the motors would carry off from there.
#[test]
fn a_venue_holds_a_child_by_the_part_it_names() {
    let rig = Rig(fixture("", "", ""));
    let at = DMat4::from_translation(DVec3::new(0.1, -0.2, 0.3))
        * DMat4::from_euler(EulerRot::ZYX, 0.3, 0.9, -0.5);
    for mount in mounts() {
        for (link, frame) in chain([0.0; 2]) {
            let mut graph = room(&rig, 0, mount, [0.0; 2]);
            for (id, edge) in [
                ("held", on("light", link, at)),
                ("further", Edge::free("held", LocalTransform::IDENTITY)),
                ("beside", Edge::free("light", LocalTransform::IDENTITY)),
            ] {
                graph.insert(node(id, NodeKind::Piece, None));
                graph.attach(id, edge, &rig).unwrap();
            }
            let solved = resolve(&graph, &rig);
            let pose = |id: &str| solved.pose(id).unwrap();
            // `at` is in housing axes, which the geometry's own are from GDTF.
            let want = three_from_gdtf() * mount * frame * three_from_gdtf().inverse() * at;
            same(pose("held").world, want, link);
            let moves = link != "Base";
            for id in ["held", "further"] {
                assert_eq!(pose(id).rides, moves, "{id} on {link}");
            }
            assert!(!pose("light").rides && !pose("beside").rides);
            let warned = moves.then(|| ("held", Warning::MovingGeometry(link.into())));
            assert_eq!(warnings(&solved), Vec::from_iter(warned), "{link}");
        }
    }
}

/// An axis that a channel has and no joint of the build turns is at an angle
/// nobody knows here, so what is on it does not stand still. One with no
/// channel, or only a light's, does.
#[test]
fn a_part_on_an_axis_some_other_control_has_is_not_taken_to_stand_still() {
    let channel = |geometry: &str, offset: &str, attribute: &str, function: &str| {
        format!(
            r#"<DMXChannel Offset="{offset}" Geometry="{geometry}"><LogicalChannel Attribute="{attribute}">{function}</LogicalChannel></DMXChannel>"#
        )
    };
    let does = |attribute: &str| {
        format!(r#"<ChannelFunction Attribute="{attribute}" Default="200/1" DMXFrom="0/1"/>"#)
    };
    let base = r#"<Axis Name="Arm"><Structure Name="Elbow"><Structure Name="Hand"/></Structure></Axis>
<Axis Name="Bracket"><Structure Name="Shelf"/></Axis><Axis Name="Lamp"><Structure Name="Hood"/></Axis>"#;
    let lamp = channel("Lamp", "6", "Dimmer", &does("Dimmer"));
    for arm in [
        channel("Arm", "5", "TiltRotate", &does("TiltRotate")),
        channel("Arm", "5", "Rot_X", &does("Rot_X")),
        // A virtual one, such as a bracket set by hand.
        channel("Arm", "None", "Tilt", &does("Tilt")),
        channel(
            "Arm",
            "5",
            "Dimmer",
            &(does("Dimmer") + &does("PanRotate").replace("0/1", "9/1")),
        ),
        // It says nothing of what it does.
        channel("Arm", "5", "NoFeature", ""),
    ] {
        let (built, imported) = &fixture("", base, &(arm.clone() + &lamp))[0];
        let moves = |link| {
            let hold = imported.hold(built, link, [0.0; 2]);
            assert_eq!(hold.missing, None, "{link}");
            hold.moves
        };
        for link in ["Arm", "Elbow", "Base.Arm.Elbow.Hand", "Yoke", "Rail"] {
            assert!(moves(link), "{link} with {arm}");
        }
        for link in ["Base", "Bracket", "Shelf", "Lamp", "Hood"] {
            assert!(!moves(link), "{link} with {arm}");
        }
    }
}

/// With a rest aim, what is on the base stays and what is on the head goes
/// where the head is drawn. A light with no motors turns whole.
#[test]
fn a_rest_aim_takes_along_what_is_on_the_part_it_turns() {
    let rig = Rig(fixture("", "", ""));
    let aim = [0.3, 0.5];
    for mount in mounts() {
        for (mode, link, stays) in [(0, "Base", true), (0, "Head", false), (1, "Can", false)] {
            let stand = |aim| {
                let mut graph = room(&rig, mode, mount, aim);
                graph.insert(node("held", NodeKind::Piece, None));
                let edge = on("light", link, DMat4::IDENTITY);
                graph.attach("held", edge, &rig).unwrap();
                let solved = resolve(&graph, &rig);
                let pose = solved.pose("held").unwrap();
                assert_eq!(pose.rides, link == "Head");
                pose.world
            };
            let (rest, aimed) = (stand([0.0; 2]), stand(aim));
            if stays {
                same(aimed, rest, link);
                continue;
            }
            // The light leaves along housing `-Y`, and it is aimed.
            let hung = hung(mount, &rig.0[mode].1);
            let want = hung * turn(aim.map(|a| a as f32));
            assert!((aimed.y_axis - want.y_axis).length() < 2e-3, "{link}");
        }
    }
}

/// A part that is not there is never guessed at: it cannot be asked for, and a
/// row that names it stands at the parent's base and says so.
#[test]
fn a_part_that_is_not_there_is_refused_and_its_rows_stand_at_the_base() {
    let clip = r#"<Structure Name="Clip"/>"#;
    let rig = Rig(fixture(clip, clip, ""));
    let (link, at) = ("Clip", DMat4::from_translation(DVec3::X));
    for (link, why) in [
        (link, LinkError::Ambiguous),
        ("Can.Bar", LinkError::Unknown),
    ] {
        for mount in mounts() {
            let mut graph = room(&rig, 0, mount, [0.3, 0.5]);
            let held = node("held", NodeKind::Piece, None);
            graph.insert(held.clone());
            let edge = on("light", link, at);
            let link = link.to_owned();
            assert_eq!(
                graph.attach("held", edge.clone(), &rig),
                Err(EdgeError::Geometry {
                    link: link.clone(),
                    why
                })
            );
            graph.insert_placed(held, edge);
            let solved = resolve(&graph, &rig);
            let pose = solved.pose("held").unwrap();
            same(
                pose.world,
                three_from_gdtf() * mount * three_from_gdtf().inverse() * at,
                &link,
            );
            assert!(pose.rides);
            let want = Warning::MissingGeometry { link, why };
            assert_eq!(warnings(&solved), [("held", want)]);
        }
    }
    let mut graph = room(&rig, 0, DMat4::IDENTITY, [0.0; 2]);
    graph.insert(node("deck", NodeKind::Piece, None));
    let floor = Edge::free("room", LocalTransform::IDENTITY);
    graph.attach("deck", floor, &rig).unwrap();
    let want = EdgeError::Geometry {
        link: "Base".into(),
        why: LinkError::Unread,
    };
    assert_eq!(
        graph.attach("light", on("deck", "Base", at), &rig),
        Err(want)
    );
}
