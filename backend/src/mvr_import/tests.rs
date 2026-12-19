use std::io::{Cursor, Write};

use glam::{DQuat, DVec3};
use zip::{write::SimpleFileOptions, ZipWriter};

use super::*;

/// A moving head written for this test: the yoke 0.1 m under the base plate,
/// the tilt pivot 0.3 m under that, a lens off the middle 0.2 m further down,
/// and five channels.
pub(crate) fn head() -> Vec<u8> {
    head_with(&["Standard"], None)
}

/// [`head`] in `modes`, all drawing `model` on the base.
fn head_with(modes: &[&str], model: Option<&[u8]>) -> Vec<u8> {
    let at = |x: f64, y: f64, z: f64| format!("{{1,0,0,{x}}}{{0,1,0,{y}}}{{0,0,1,{z}}}{{0,0,0,1}}");
    let channel = |geometry: &str,
                   offset: &str,
                   attribute: &str,
                   rest: &str,
                   from: f64,
                   to: f64| {
        format!(
            r#"<DMXChannel DMXBreak="1" Offset="{offset}" Geometry="{geometry}" InitialFunction="{geometry}_{attribute}.{attribute}.{attribute} 1"><LogicalChannel Attribute="{attribute}"><ChannelFunction Name="{attribute} 1" Attribute="{attribute}" DMXFrom="0/1" Default="{rest}" PhysicalFrom="{from}" PhysicalTo="{to}"/></LogicalChannel></DMXChannel>"#
        )
    };
    let channels = channel("Yoke", "1,2", "Pan", "32768/2", -270.0, 270.0)
        + &channel("Head", "3,4", "Tilt", "32768/2", -135.0, 135.0)
        + &channel("Beam", "5", "Dimmer", "0/1", 0.0, 1.0);
    let xml = format!(
        r#"<GDTF DataVersion="1.2"><FixtureType Name="Probe" Manufacturer="Synthetic">
<Models><Model Name="Body" File="body"/></Models>
<Geometries><Geometry Name="Base" Model="Body"><Axis Name="Yoke" Position="{}"><Axis Name="Head" Position="{}">
<Beam Name="Beam" Position="{}"/></Axis></Axis></Geometry></Geometries>
<DMXModes>{}</DMXModes>
</FixtureType></GDTF>"#,
        at(0.0, 0.0, -0.1),
        at(0.0, 0.0, -0.3),
        at(0.02, 0.03, -0.2),
        modes
            .iter()
            .map(|mode| format!(
                r#"<DMXMode Name="{mode}" Geometry="Base"><DMXChannels>{channels}</DMXChannels></DMXMode>"#
            ))
            .collect::<String>(),
    );
    let mut entries = vec![("description.xml", xml.as_bytes())];
    entries.extend(model.map(|glb| ("models/gltf/body.glb", glb)));
    archive(&entries)
}

/// One triangle under a texture `side` pixels across.
fn glb(side: u32) -> Vec<u8> {
    let mut png = Cursor::new(Vec::new());
    image::RgbaImage::new(side, side)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let mut bin = Vec::new();
    for v in [0.2_f32, 0.0, 0.0, 0.0, 0.3, 0.0, 0.0, 0.0, 0.4] {
        bin.extend(v.to_le_bytes());
    }
    bin.extend(png.get_ref());
    let mut json = serde_json::to_vec(&serde_json::json!({
        "asset": { "version": "2.0" },
        "scenes": [{ "nodes": [0] }],
        "nodes": [{ "mesh": 0 }],
        "meshes": [{ "primitives": [{ "attributes": { "POSITION": 0 }, "material": 0 }] }],
        "materials": [{ "pbrMetallicRoughness": { "baseColorTexture": { "index": 0 } } }],
        "textures": [{ "source": 0 }],
        "images": [{ "bufferView": 1, "mimeType": "image/png" }],
        "accessors": [{ "bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3",
            "min": [0, 0, 0], "max": [0.2, 0.3, 0.4] }],
        "bufferViews": [
            { "buffer": 0, "byteLength": 36 },
            { "buffer": 0, "byteOffset": 36, "byteLength": png.get_ref().len() },
        ],
        "buffers": [{ "byteLength": bin.len() }],
    }))
    .unwrap();
    json.resize(json.len().next_multiple_of(4), b' ');
    bin.resize(bin.len().next_multiple_of(4), 0);
    let word = |n: usize| u32::try_from(n).unwrap().to_le_bytes();
    let length = word(28 + json.len() + bin.len());
    let head = [*b"glTF", word(2), length, word(json.len()), *b"JSON"].concat();
    [head, json, word(bin.len()).into(), b"BIN\0".into(), bin].concat()
}

pub(crate) fn archive(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, bytes) in entries {
        zip.start_file(*name, SimpleFileOptions::default()).unwrap();
        zip.write_all(bytes).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

fn scene(objects: &str) -> Mvr {
    scene_with(objects, &[("Probe.gdtf", &head())])
}

fn scene_with(objects: &str, files: &[(&str, &[u8])]) -> Mvr {
    let xml = format!(
        r#"<GeneralSceneDescription verMajor="1" verMinor="6"><Scene><Layers>
<Layer uuid="layer"><ChildList>{objects}</ChildList></Layer></Layers></Scene></GeneralSceneDescription>"#
    );
    let scene = ("GeneralSceneDescription.xml", xml.as_bytes());
    Mvr::read(archive(&[&[scene], files].concat())).unwrap()
}

/// `axes` are the images of X, Y and Z; `at` is in millimetres.
fn matrix(axes: &str, at: [f64; 3]) -> String {
    let [x, y, z] = at;
    format!("<Matrix>{axes}{{{x},{y},{z}}}</Matrix>")
}

const STRAIGHT: &str = "{1,0,0}{0,1,0}{0,0,1}";
const QUARTER_ABOUT_Z: &str = "{0,1,0}{-1,0,0}{0,0,1}";
const QUARTER_ABOUT_X: &str = "{1,0,0}{0,0,1}{0,-1,0}";
const QUARTER_ABOUT_Y: &str = "{0,0,-1}{0,1,0}{1,0,0}";

/// A fixture of the probe, named as some writers name it, without `.gdtf`.
fn fixture(uuid: &str, matrix: &str, mode: &str, address: u32) -> String {
    format!(
        r#"<Fixture uuid="{uuid}">{matrix}<GDTFSpec>Probe</GDTFSpec><GDTFMode>{mode}</GDTFMode>
<Addresses><Address break="0">{address}</Address></Addresses></Fixture>"#
    )
}

fn index(plan: &Plan, uuid: &str) -> usize {
    plan.nodes
        .iter()
        .position(|n| n.object.uuid == uuid)
        .unwrap()
}

/// Where the node stands on the stage, up its chain of parents.
fn pose(plan: &Plan, uuid: &str) -> DAffine3 {
    let mut node = &plan.nodes[index(plan, uuid)];
    let mut pose = DAffine3::from_mat4(node.local.matrix());
    while let Some(parent) = node.object.parent {
        node = &plan.nodes[parent];
        pose = DAffine3::from_mat4(node.local.matrix()) * pose;
    }
    pose
}

#[track_caller]
fn near(got: DVec3, want: [f64; 3]) {
    let want = DVec3::from(want);
    assert!(got.distance(want) < 1e-6, "{got} for {want}");
}

#[test]
fn fixtures_stand_and_point_where_the_scene_has_them() {
    let group = format!(
        r#"<GroupObject uuid="group">{}<ChildList>{}</ChildList></GroupObject>"#,
        matrix(QUARTER_ABOUT_Z, [0.0, 2000.0, 5000.0]),
        fixture("a", &matrix(STRAIGHT, [1000.0, 0.0, 0.0]), "Standard", 513),
    );
    let at = [1000.0, 2000.0, 5000.0];
    let mvr = scene(&format!(
        "{group}{}{}{}{}",
        fixture("b", &matrix(QUARTER_ABOUT_X, at), "Standard", 0),
        fixture("c", &matrix(QUARTER_ABOUT_Y, at), "Standard", 510),
        fixture("d", &matrix(STRAIGHT, at), "Missing", 1),
        fixture("e", &matrix(STRAIGHT, at), "Standard", 1).replace("Probe<", "Absent<"),
    ));
    let plan = plan(&mvr).unwrap();

    // The origin of a fixture's frame is its tilt pivot, 0.4 m from the base
    // plate the file places, and its beam rests along -Y.
    for (uuid, pivot, aim) in [
        ("a", [0.0, 4.6, 3.0], [0.0, -1.0, 0.0]),
        ("b", [-1.0, 5.0, 2.4], [0.0, 0.0, 1.0]),
        ("c", [-0.6, 5.0, 2.0], [1.0, 0.0, 0.0]),
    ] {
        let pose = pose(&plan, uuid);
        near(pose.translation, pivot);
        near(pose.transform_vector3(DVec3::NEG_Y), aim);
    }
    // And the lens, through the same build the stage draws.
    let id = plan.nodes[index(&plan, "b")].fixture.as_ref().unwrap();
    let definition = &plan.definitions[id.definition.as_ref().unwrap()];
    let built = &definition.library.as_ref().unwrap().built;
    let lens = built
        .housing_from_spec
        .as_dmat4()
        .transform_point3(DVec3::new(0.02, 0.03, -0.6));
    near(pose(&plan, "b").transform_point3(lens), [-1.02, 5.03, 2.6]);

    assert_eq!(plan.definitions.len(), 1);
    let patched = |uuid| {
        let node = &plan.nodes[index(&plan, uuid)];
        let patch = node.fixture.as_ref().unwrap().patch;
        (
            patch.map(|p| (p.universe(), p.address())),
            node.warnings.as_slice(),
        )
    };
    assert_eq!(patched("a"), (Some((2, 1)), [].as_slice()));
    assert_eq!(patched("b"), (None, [Warning::Unpatched].as_slice()));
    assert_eq!(patched("c"), (None, [Warning::BadAddress(510)].as_slice()));
    for uuid in ["d", "e"] {
        let (patch, warnings) = patched(uuid);
        assert_eq!(patch, None);
        assert!(matches!(warnings, [Warning::Unresolved(_)]), "{warnings:?}");
        near(pose(&plan, uuid).translation, [-1.0, 5.0, 2.0]);
    }
}

#[test]
fn scale_and_mirroring_stay_out_of_the_stage_and_in_the_meshes() {
    let mvr = scene(&format!(
        r#"<GroupObject uuid="group">{}<ChildList><SceneObject uuid="set">{}</SceneObject>{}</ChildList></GroupObject>"#,
        matrix("{2,0,0}{0,-1,0}{0,0,1}", [0.0, 0.0, 1000.0]),
        matrix(STRAIGHT, [1000.0, 1000.0, 0.0]),
        fixture("a", &matrix(STRAIGHT, [1000.0, 1000.0, 0.0]), "Standard", 1),
    ));
    let before = plan(&mvr).unwrap();
    let corner = DVec3::new(500.0, 0.0, 0.0);
    let set = index(&before, "set");
    near(pose(&before, "set").translation, [-2.0, 1.0, -1.0]);
    near(
        (pose(&before, "set") * before.nodes[set].from_mvr).transform_point3(corner),
        [-3.0, 1.0, -1.0],
    );
    near(pose(&before, "a").translation, [-2.0, 0.6, -1.0]);
    near(
        pose(&before, "a").transform_vector3(DVec3::NEG_Y),
        [0.0, -1.0, 0.0],
    );
    for uuid in ["group", "set", "a"] {
        let warnings = &before.nodes[index(&before, uuid)].warnings;
        assert!(warnings.contains(&Warning::NotRigid), "{warnings:?}");
    }

    // Turning the group and the object in it leaves each its own shape.
    let turn = DQuat::from_rotation_y(0.7) * DQuat::from_rotation_x(0.3);
    let moves: Vec<_> = ["group", "set"]
        .map(|uuid| {
            let i = index(&before, uuid);
            let local = before.nodes[i].local;
            let to = LocalTransform::new(local.translation() + DVec3::ONE, turn * local.rotation())
                .unwrap();
            (i, to)
        })
        .into();
    let matrices: Vec<_> = moves
        .iter()
        .map(|&(i, to)| {
            let uuid = before.nodes[i].object.uuid.as_str();
            (uuid, before.matrix(i, to).unwrap())
        })
        .collect();
    let edited = mvr.with_matrices(&matrices).unwrap();
    let after = plan(&edited).unwrap();
    for (i, to) in moves {
        assert!(after.nodes[i].local.matrix().abs_diff_eq(to.matrix(), 1e-9));
        assert!(after.nodes[i]
            .from_mvr
            .abs_diff_eq(before.nodes[i].from_mvr, 1e-9));
    }
}

#[test]
fn a_moved_node_writes_the_matrix_that_puts_it_there() {
    let mvr = scene(&format!(
        r#"<GroupObject uuid="group">{}<ChildList>{}</ChildList></GroupObject>"#,
        matrix(QUARTER_ABOUT_Z, [0.0, 2000.0, 5000.0]),
        fixture("a", &matrix(STRAIGHT, [1000.0, 0.0, 0.0]), "Standard", 1),
    ));
    let before = plan(&mvr).unwrap();

    let unmoved: Vec<_> = before
        .nodes
        .iter()
        .enumerate()
        .filter(|(_, n)| n.object.parent.is_some())
        .map(|(i, n)| (n.object.uuid.as_str(), before.matrix(i, n.local).unwrap()))
        .collect();
    assert!(mvr.with_matrices(&unmoved).unwrap().bytes() == mvr.bytes());

    // A metre up and a quarter turn about the vertical.
    let a = index(&before, "a");
    let local = before.nodes[a].local;
    let to = LocalTransform::new(
        local.translation() + DVec3::Y,
        DQuat::from_rotation_y(std::f64::consts::FRAC_PI_2) * local.rotation(),
    )
    .unwrap();
    let written = before.matrix(a, to).unwrap();
    let want = [
        [0., 1., 0.],
        [-1., 0., 0.],
        [0., 0., 1.],
        [1000., 0., 1000.],
    ];
    for (got, want) in written.0.into_iter().zip(want) {
        near(DVec3::from(got), want);
    }

    // There and back, through the file each time, lands where it began.
    let mut current = mvr.clone();
    for step in 0..20 {
        let plan = plan(&current).unwrap();
        let target = if step % 2 == 0 { to } else { local };
        let moved = plan.matrix(a, target).unwrap();
        current = current.with_matrices(&[("a", moved)]).unwrap();
    }
    let end = current.objects()[a].matrix;
    for (got, want) in end.0.into_iter().zip(mvr.objects()[a].matrix.0) {
        near(DVec3::from(got), want);
    }
}

#[test]
fn a_flat_piece_can_turn_but_its_children_cannot_move_out_of_its_plane() {
    for axes in [
        "{0,0,0}{0,1,0}{0,0,1}",
        "{1,0,0}{0,0,0}{0,0,1}",
        "{1,0,0}{0,1,0}{0,0,0}",
    ] {
        let flat = matrix(axes, [0.; 3]);
        let mvr = scene(&format!(
            r#"<GroupObject uuid="flat">{flat}<ChildList><SceneObject uuid="child">{}</SceneObject></ChildList></GroupObject>"#,
            matrix(STRAIGHT, [0.; 3]),
        ));
        let before = plan(&mvr).unwrap();
        let turn = LocalTransform::new(DVec3::ZERO, DQuat::from_rotation_x(0.5)).unwrap();
        let i = index(&before, "flat");
        let matrix = before.matrix(i, turn).unwrap();
        let edited = mvr.with_matrices(&[("flat", matrix)]).unwrap();
        let after = plan(&edited).unwrap();
        assert!(after.nodes[i]
            .local
            .matrix()
            .abs_diff_eq(turn.matrix(), 1e-9));
        let child = index(&after, "child");
        let away = LocalTransform::new(DVec3::Y, DQuat::IDENTITY).unwrap();
        assert_eq!(after.matrix(child, away), None);
        assert_eq!(
            after.matrix(child, after.nodes[child].local),
            Some(after.nodes[child].object.matrix)
        );
    }
}

#[test]
fn storing_a_rotated_rig_does_not_mark_it_as_edited() {
    let (s, c) = 30_f64.to_radians().sin_cos();
    let axes = format!("{{{c},{s},0}}{{-{s},{c},0}}{{0,0,1}}");
    let mvr = scene(&format!(
        r#"<GroupObject uuid="bar">{}</GroupObject>"#,
        matrix(&axes, [1., 2., 3.]),
    ));
    let plan = plan(&mvr).unwrap();
    let i = index(&plan, "bar");
    let stored = serde_json::json!(plan.nodes[i].local).to_string();
    let read = serde_json::from_str(&stored).unwrap();
    assert_eq!(plan.matrix(i, read), Some(mvr.objects()[i].matrix));
}

#[test]
fn only_the_lowest_break_is_patched_and_only_where_luma_can_send() {
    let last = u32::from(MAX_UNIVERSE) * 512;
    for (addresses, patched, warned) in [
        (
            vec![(1, 513), (0, 0)],
            None,
            vec![Warning::ExtraAddresses, Warning::Unpatched],
        ),
        (vec![(0, 0), (1, 0)], None, vec![Warning::Unpatched]),
        (
            vec![(1, 513), (0, 7)],
            Some((1, 7)),
            vec![Warning::ExtraAddresses],
        ),
        (vec![(0, 7), (1, 0)], Some((1, 7)), vec![]),
        (vec![(0, last - 4)], Some((MAX_UNIVERSE, 508)), vec![]),
        (
            vec![(0, last + 1)],
            None,
            vec![Warning::BadAddress(last + 1)],
        ),
    ] {
        let list: String = addresses
            .iter()
            .map(|(at, address)| format!(r#"<Address break="{at}">{address}</Address>"#))
            .collect();
        let mvr = scene(
            &fixture("a", "", "Standard", 1).replace(r#"<Address break="0">1</Address>"#, &list),
        );
        let plan = plan(&mvr).unwrap();
        let node = &plan.nodes[index(&plan, "a")];
        let patch = node.fixture.as_ref().unwrap().patch;
        assert_eq!(
            patch.map(|p| (p.universe(), p.address())),
            patched,
            "{list}"
        );
        assert_eq!(node.warnings, warned, "{list}");
    }
}

/// Modes of one file share its model and other files do not, so the same room
/// holds four modes of one file and not one mode of each of four.
#[test]
fn a_scene_holds_only_so_much_whatever_its_files_ask_for() {
    let model = glb(256);
    let modes = ["a", "b", "c", "d"];
    let file = head_with(&modes, Some(&model));
    let named = |spec: &str, mode: &str| {
        fixture(&format!("{spec}{mode}"), "", mode, 1).replace("Probe<", &format!("{spec}<"))
    };
    let pixels = 256 * 256 * 4;

    let one = scene_with(&modes.map(|m| named("w", m)).concat(), &[("w.gdtf", &file)]);
    let (definitions, ids) = define(&one, 2 * pixels);
    assert_eq!(definitions.len(), 4);
    assert!(ids.values().all(Result::is_ok));

    // Each a little larger than the last, so that no two are one file.
    let files = ["w", "x", "y", "z"];
    let archived: Vec<_> = files
        .iter()
        .zip(0..)
        .map(|(_, n)| head_with(&modes, Some(&glb(256 + n))))
        .collect();
    let names = files.map(|f| format!("{f}.gdtf"));
    let entries: Vec<_> = names
        .iter()
        .zip(&archived)
        .map(|(n, f)| (&**n, &**f))
        .collect();
    let four = scene_with(&files.map(|f| named(f, "a")).concat(), &entries);
    let (definitions, ids) = define(&four, 2 * pixels);
    assert_eq!(definitions.len(), 1);
    assert!(ids[&("w", "a")].is_ok() && ids[&("z", "a")].is_err());
    assert_eq!(define(&four, MAX_HELD).0.len(), 4);
}

#[test]
fn a_scene_reads_only_so_many_files() {
    let objects: String = (0..=MAX_GDTFS)
        .map(|i| fixture(&i.to_string(), "", "Standard", 1).replace("Probe<", &format!("{i:04}<")))
        .collect();
    let head = head();
    let names: Vec<_> = (0..=MAX_GDTFS).map(|i| format!("{i:04}.gdtf")).collect();
    let files: Vec<_> = names.iter().map(|n| (&**n, &*head)).collect();
    let mvr = scene_with(&objects, &files);
    let plan = plan(&mvr).unwrap();
    let unresolved = |n: &&Node| matches!(n.warnings[..], [Warning::Unresolved(_)]);
    assert_eq!(plan.nodes.iter().filter(unresolved).count(), 1);
}
