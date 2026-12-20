use std::collections::HashSet;
use std::io::{Cursor, Write};

use glam::DVec3;
use luma_scene::asset::Placement;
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

fn single(node: &Node<'_>) -> Option<Footprint> {
    let blocks = node.fixture.as_ref().unwrap().patch.as_ref()?;
    let &[(0, at)] = blocks.as_slice() else {
        panic!("expected a single break")
    };
    Some(at)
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
        "{group}{}{}{}{}{}{}",
        fixture("b", &matrix(QUARTER_ABOUT_X, at), "Standard", 101),
        fixture("c", &matrix(QUARTER_ABOUT_Y, at), "Standard", 201),
        fixture("f", &matrix(STRAIGHT, at), "Standard", 0),
        fixture("g", &matrix(STRAIGHT, at), "Standard", 510),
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
        let patch = single(node);
        (
            patch.map(|p| (p.universe(), p.address())),
            node.warnings.as_slice(),
        )
    };
    assert_eq!(patched("a"), (Some((2, 1)), [].as_slice()));
    assert_eq!(patched("b").0, Some((1, 101)));
    assert_eq!(patched("f"), (None, [Warning::Unpatched].as_slice()));
    assert_eq!(patched("g"), (None, [Warning::BadAddress(510)].as_slice()));
    // A missing or conflicting address does not move a light in its housing.
    for uuid in ["f", "g"] {
        near(pose(&plan, uuid).translation, [-1.0, 4.6, 2.0]);
    }
    for uuid in ["d", "e"] {
        let (patch, warnings) = patched(uuid);
        assert_eq!(patch, None);
        assert!(matches!(warnings, [Warning::Unresolved(_)]), "{warnings:?}");
        near(pose(&plan, uuid).translation, [-1.0, 5.0, 2.0]);
    }
}

#[test]
fn scale_and_mirroring_stay_out_of_the_stage_and_in_the_models() {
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
    // Only the light is drawn without: the others take it into their models.
    for (uuid, warned) in [("group", false), ("set", false), ("a", true)] {
        let warnings = &before.nodes[index(&before, uuid)].warnings;
        assert_eq!(warnings.contains(&Warning::NotRigid), warned);
    }
}

/// A GLB written for this test: one triangle whose texture is another file.
fn triangle() -> Vec<u8> {
    let positions = [[0.0_f32, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
    let binary: Vec<u8> = positions
        .as_flattened()
        .iter()
        .flat_map(|v| v.to_le_bytes())
        .collect();
    let mut json = serde_json::json!({
        "asset": {"version": "2.0"},
        "scene": 0,
        "scenes": [{"nodes": [0]}],
        "nodes": [{"mesh": 0}],
        "meshes": [{"primitives": [{"attributes": {"POSITION": 0}, "material": 0}]}],
        "materials": [{"pbrMetallicRoughness": {"baseColorTexture": {"index": 0}}}],
        "textures": [{"source": 0}],
        "images": [{"uri": "paint.png"}],
        "accessors": [{"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3",
            "min": [0, 0, 0], "max": [1, 1, 0]}],
        "bufferViews": [{"buffer": 0, "byteLength": binary.len()}],
        "buffers": [{"byteLength": binary.len()}],
    })
    .to_string()
    .into_bytes();
    json.resize(json.len().next_multiple_of(4), b' ');
    let length = 12 + 8 + json.len() + 8 + binary.len();
    let mut glb = b"glTF".to_vec();
    glb.extend(
        [2, length as u32, json.len() as u32]
            .map(u32::to_le_bytes)
            .concat(),
    );
    glb.extend(b"JSON");
    glb.extend(json);
    glb.extend((binary.len() as u32).to_le_bytes());
    glb.extend(b"BIN\0");
    glb.extend(binary);
    glb
}

fn drawn(symdefs: &str, objects: &str, files: &[(&str, &[u8])]) -> Mvr {
    let xml = format!(
        r#"<GeneralSceneDescription verMajor="1" verMinor="6"><Scene><AUXData>{symdefs}</AUXData>
<Layers><Layer uuid="layer"><ChildList>{objects}</ChildList></Layer></Layers></Scene></GeneralSceneDescription>"#
    );
    let mut entries = vec![("GeneralSceneDescription.xml", xml.as_bytes())];
    entries.extend_from_slice(files);
    Mvr::read(archive(&entries)).unwrap()
}

fn model(name: &str, matrix: &str) -> String {
    format!(r#"<Geometry3D fileName="{name}">{matrix}</Geometry3D>"#)
}

fn symbol(symdef: &str, matrix: &str) -> String {
    format!(r#"<Symbol uuid="use" symdef="{symdef}">{matrix}</Symbol>"#)
}

fn symdef(uuid: &str, children: &str) -> String {
    format!(r#"<Symdef uuid="{uuid}"><ChildList>{children}</ChildList></Symdef>"#)
}

fn object(uuid: &str, matrix: &str, geometry: &str) -> String {
    format!(
        r#"<SceneObject uuid="{uuid}">{matrix}<Geometries>{geometry}</Geometries></SceneObject>"#
    )
}

/// The corners of every triangle the node draws, on the stage.
fn corners(plan: &Plan, models: &models::Models, uuid: &str) -> Vec<DVec3> {
    let Some((file, placement)) = models.of[index(plan, uuid)] else {
        return Vec::new();
    };
    let glb = luma_scene::mesh::import::from_slice(&models.files[file].data)
        .unwrap()
        .glb;
    let worlds = glb.world_matrices(placement.matrix(), &HashMap::new());
    let stands = pose(plan, uuid);
    let mut corners = Vec::new();
    for (node, world) in glb.nodes.iter().zip(worlds) {
        for primitive in node.primitives.iter().map(|&p| &glb.primitives[p]) {
            let vertices = primitive.vertices.iter();
            corners.extend(vertices.map(|v| {
                let at = world.transform_point3(v.position.into());
                stands.transform_point3(at.as_dvec3())
            }));
        }
    }
    corners
}

fn paint() -> Vec<u8> {
    let mut paint = Cursor::new(Vec::new());
    image::RgbaImage::from_pixel(1, 1, image::Rgba([200, 100, 50, 255]))
        .write_to(&mut paint, image::ImageFormat::Png)
        .unwrap();
    paint.into_inner()
}

/// [`triangle`]'s corners where MVR's `(x, y, z)` millimetres have them, through
/// `place`, on the stage.
fn placed(place: impl Fn(DVec3) -> DVec3) -> Vec<DVec3> {
    // Y-up metres (1, 0, 0) and (0, 1, 0) are MVR's X and Z.
    [DVec3::ZERO, DVec3::X, DVec3::Z]
        .map(|corner| {
            let at = place(corner * 1000.0) / 1000.0;
            DVec3::new(-at.x, at.z, at.y)
        })
        .into()
}

#[track_caller]
fn all_near(got: &[DVec3], want: &[DVec3]) {
    assert_eq!(got.len(), want.len(), "{got:?} for {want:?}");
    for want in want {
        assert!(
            got.iter().any(|got| got.distance(*want) < 1e-4),
            "{got:?} for {want:?}"
        );
    }
}

#[test]
fn models_stand_where_the_file_has_them() {
    let symdefs = [
        // Named in another case than it is used by.
        symdef(
            "OUTER",
            &[
                model(
                    "box.glb",
                    &matrix("{-1,0,0}{0,1,0}{0,0,1}", [100.0, 0.0, 0.0]),
                ),
                symbol("inner", &matrix(STRAIGHT, [0.0, 0.0, 1000.0])),
            ]
            .concat(),
        ),
        symdef(
            "inner",
            &model("box.glb", &matrix(QUARTER_ABOUT_X, [0.0; 3])),
        ),
    ]
    .concat();
    let geometry = [
        model("box.glb", &matrix(STRAIGHT, [0.0, 0.0, 300.0])),
        symbol("outer", &matrix("{2,0,0}{0,1,0}{0,0,1}", [0.0, 500.0, 0.0])),
        model("gone", ""),
        symbol("nowhere", ""),
    ]
    .concat();
    let group = format!(
        r#"<GroupObject uuid="group">{}<ChildList>{}</ChildList></GroupObject>"#,
        matrix(QUARTER_ABOUT_Z, [0.0, 2000.0, 5000.0]),
        object("set", &matrix(STRAIGHT, [1000.0, 0.0, 0.0]), &geometry),
    );
    let mvr = drawn(
        &symdefs,
        &group,
        &[
            ("box.glb", &triangle()),
            ("paint.png", &paint()),
            ("notes/photo.jpg", b"unused"),
            ("unused.glb", b"unused"),
        ],
    );
    let plan = plan(&mvr).unwrap();
    let models = models::models(&mvr, &plan).unwrap();

    let set = |v: DVec3| {
        // The object in the group, and the group's quarter turn about Z.
        let v = v + DVec3::X * 1000.0;
        DVec3::new(-v.y, v.x + 2000.0, v.z + 5000.0)
    };
    let outer = |v: DVec3| set(DVec3::new(v.x * 2.0, v.y + 500.0, v.z));
    let want = [
        placed(|v| set(v + DVec3::Z * 300.0)),
        placed(|v| outer(DVec3::new(100.0 - v.x, v.y, v.z))),
        // A quarter turn about X takes Y to Z and Z to -Y.
        placed(|v| outer(DVec3::new(v.x, -v.z, v.y + 1000.0))),
    ]
    .concat();
    all_near(&corners(&plan, &models, "set"), &want);

    assert_eq!(models.files.len(), 1, "one object, one model");
    let made = luma_scene::mesh::import::from_slice(&models.files[0].data).unwrap();
    assert_eq!(&*made.glb.images[0].rgba, [200, 100, 50, 255]);
    let lost = models.lost.iter();
    let lacks = lost.filter(|(why, _)| why.contains("lacks"));
    let lacks: Vec<_> = lacks.map(|(_, what)| what.as_str()).collect();
    assert_eq!(lacks, ["gone.3ds", "nowhere"]);
    let used = HashSet::from(["box.glb", "paint.png"].map(str::to_owned));
    assert_eq!(models.used, used);
    assert_eq!(models.of[index(&plan, "group")], None);
}

/// Programs write a turned object's axes to six digits, so no two objects of
/// one model come out quite alike.
#[test]
fn objects_that_only_stand_and_turn_share_their_models_own_bytes() {
    let alone = glb(1);
    let turned = |degrees: f64| {
        let (s, c) = degrees.to_radians().sin_cos();
        let axes = format!(
            "{{{c:.6},{s:.6},0.000000}}{{{:.6},{c:.6},0.000000}}{{0,0,1}}",
            -s
        );
        matrix(&axes, [degrees * 100.0, 250.0, 33.3])
    };
    let objects: String = (0..40)
        .map(|n| {
            object(
                &n.to_string(),
                &turned(f64::from(n) * 9.1),
                &model("a.glb", ""),
            )
        })
        .collect();
    let bent = [
        ("big", "{2,0,0}{0,2,0}{0,0,2}"),
        ("mirrored", "{-1,0,0}{0,1,0}{0,0,1}"),
        ("sheared", "{1,0.5,0}{0,1,0}{0,0,3}"),
    ]
    .map(|(uuid, axes)| object(uuid, &matrix(axes, [0.0; 3]), &model("a.glb", "")))
    .concat();
    let mvr = drawn("", &[objects, bent].concat(), &[("a.glb", &alone)]);
    let plan = plan(&mvr).unwrap();
    let models = models::models(&mvr, &plan).unwrap();
    let [file] = &models.files[..] else {
        panic!("{} files", models.files.len());
    };
    assert!(file.data == alone);
    let as_it_is = Some((0, Placement::IDENTITY));
    assert!((0..40).all(|n| models.of[index(&plan, &n.to_string())] == as_it_is));
    for uuid in ["big", "mirrored", "sheared"] {
        let (file, placement) = models.of[index(&plan, uuid)].unwrap();
        assert_eq!(file, 0);
        assert!(!placement.is_identity(), "{uuid}");
    }
}

/// Symbols inside symbols are one file, wherever and however they are placed.
#[test]
fn objects_that_place_one_symbol_share_what_it_is_put_together_as() {
    let symdefs = [
        symdef(
            "stack",
            &[
                model("a.glb", ""),
                symbol("pair", &matrix(STRAIGHT, [0.0, 0.0, 900.0])),
            ]
            .concat(),
        ),
        symdef(
            "pair",
            &[
                model("a.glb", &matrix("{-1,0,0}{0,1,0}{0,0,1}", [0.0; 3])),
                model("a.glb", &matrix(QUARTER_ABOUT_Z, [400.0, 0.0, 0.0])),
            ]
            .concat(),
        ),
        symdef("again", &symbol("stack", &matrix(STRAIGHT, [5.0; 3]))),
    ]
    .concat();
    let bent = "{0,-2,0}{1,0.5,0}{0,0,1}";
    let objects = [
        object("plain", "", &symbol("stack", "")),
        object(
            "moved",
            &matrix(QUARTER_ABOUT_X, [9e3; 3]),
            &symbol("stack", ""),
        ),
        object(
            "bent",
            &matrix(bent, [70.0, 0.0, 0.0]),
            &symbol("stack", ""),
        ),
        object("inside", "", &symbol("again", &matrix(bent, [0.0; 3]))),
    ]
    .concat();
    let mvr = drawn(
        &symdefs,
        &objects,
        &[("a.glb", &triangle()), ("paint.png", &paint())],
    );
    let plan = plan(&mvr).unwrap();
    let models = models::models(&mvr, &plan).unwrap();
    assert_eq!(models.files.len(), 1);

    let stack = |place: &dyn Fn(DVec3) -> DVec3| {
        let up = DVec3::Z * 900.0;
        [
            placed(place),
            placed(|v| place(DVec3::new(-v.x, v.y, v.z) + up)),
            placed(|v| place(DVec3::new(400.0 - v.y, v.x, v.z) + up)),
        ]
        .concat()
    };
    let bend = |v: DVec3| DVec3::new(v.y, 0.5 * v.y - 2.0 * v.x, v.z);
    for (uuid, want) in [
        ("plain", stack(&|v| v)),
        ("moved", stack(&|v| DVec3::new(v.x, -v.z, v.y) + 9e3)),
        ("bent", stack(&|v| bend(v) + DVec3::X * 70.0)),
        ("inside", stack(&|v| bend(v + 5.0))),
    ] {
        all_near(&corners(&plan, &models, uuid), &want);
    }
}

#[test]
fn a_model_that_cannot_be_drawn_is_named_and_one_out_of_reach_refused() {
    let rig = |at: &str, data: &[u8]| {
        let mvr = drawn(
            "",
            &object("truss", "", &model("leg.3ds", at)),
            &[("leg.3ds", data)],
        );
        let plan = plan(&mvr).unwrap();
        models::models(&mvr, &plan).map(|models| (models.of, models.lost))
    };
    let (of, lost) = rig("", b"not a model").unwrap();
    assert!(of.iter().all(Option::is_none));
    let [(why, name)] = &Vec::from_iter(lost)[..] else {
        panic!("one line")
    };
    assert!(why.contains("cannot be read") && name == "leg.3ds", "{why}");
    assert!(rig(&matrix(STRAIGHT, [1e60, 0.0, 0.0]), b"").is_err());
}

/// A light is drawn from its GDTF. One without a definition is drawn as the
/// scene draws it, or it would be missing from the room.
#[test]
fn a_light_without_a_definition_uses_its_scene_model_if_present() {
    let at = matrix(QUARTER_ABOUT_X, [1000.0, 2000.0, 5000.0]);
    let with_model = |uuid: &str, address: u32, geometry: &str| {
        fixture(uuid, &at, "Standard", address).replace(
            "</Fixture>",
            &format!("<Geometries>{geometry}</Geometries></Fixture>"),
        )
    };
    let body = model("a.glb", "");
    let mvr = drawn(
        "",
        &[
            with_model("patched", 1, &body),
            with_model("spare", 0, &body).replace("Probe<", "Missing<"),
            with_model("known", 0, &body),
            with_model("bare", 0, ""),
        ]
        .concat(),
        &[
            ("Probe.gdtf", &head()),
            ("a.glb", &triangle()),
            ("paint.png", &paint()),
        ],
    );
    let plan = plan(&mvr).unwrap();
    let models = models::models(&mvr, &plan).unwrap();
    assert_eq!(models.of[index(&plan, "patched")], None);
    // A quarter turn about X takes Y to Z and Z to -Y. That its GDTF says where
    // a housing sits does not move the scene's model.
    let want = placed(|v| DVec3::new(v.x + 1000.0, 2000.0 - v.z, v.y + 5000.0));
    all_near(&corners(&plan, &models, "spare"), &want);
    assert_eq!(models.of[index(&plan, "bare")], None);
    assert_eq!(models.of[index(&plan, "known")], None);
    assert!(plan.nodes[index(&plan, "patched")]
        .warnings
        .contains(&Warning::Ignored("Geometries".into())));
}

#[test]
fn symbols_cannot_place_without_end() {
    let twice = |of: &str| symbol(of, "").repeat(2);
    let refused = |symdefs: String| {
        let mvr = drawn(&symdefs, &object("a", "", &symbol("0", "")), &[]);
        models::models(&mvr, &plan(&mvr).unwrap()).err().unwrap()
    };
    assert!(refused(symdef("0", &twice("0"))).contains("nested"));
    // No cycle, and nothing at the bottom: a million visits all the same.
    let doubling: String = (0..20)
        .map(|i| symdef(&i.to_string(), &twice(&(i + 1).to_string())))
        .collect();
    assert!(refused(doubling + &symdef("20", "")).contains("too much"));
}

#[test]
fn an_address_on_a_mode_without_channels_is_reported() {
    let file = archive(&[(
        "description.xml",
        br#"<GDTF DataVersion="1.2"><FixtureType Name="Fixed">
        <Geometries><Geometry Name="Base"><Beam Name="Lamp" BeamAngle="20"/></Geometry></Geometries>
        <DMXModes><DMXMode Name="Static" Geometry="Base"><DMXChannels/></DMXMode></DMXModes>
        </FixtureType></GDTF>"#,
    )]);
    let mvr = scene_with(&fixture("a", "", "Static", 21), &[("Probe.gdtf", &file)]);
    let plan = plan(&mvr).unwrap();
    let node = &plan.nodes[index(&plan, "a")];
    assert!(node.has_definition());
    assert_eq!(single(node), None);
    assert_eq!(node.warnings, [Warning::ExtraAddresses]);
}

#[test]
fn a_single_break_keeps_its_own_address_only_where_it_fits() {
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
        let patch = single(node);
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
    let Definitions {
        definitions, ids, ..
    } = define(&one, 2 * pixels).unwrap();
    assert_eq!(definitions.len(), 4);
    assert!(ids.values().all(|m| m.definition.is_ok()));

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
    let Definitions {
        definitions, ids, ..
    } = define(&four, 2 * pixels).unwrap();
    assert_eq!(definitions.len(), 1);
    assert!(ids[&("w", "a")].definition.is_ok() && ids[&("z", "a")].definition.is_err());
    assert_eq!(define(&four, MAX_HELD).unwrap().definitions.len(), 4);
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

#[test]
fn a_multipatch_cannot_take_its_parents_channels_by_coming_first() {
    let parent = fixture("parent", "", "Standard", 1);
    let child = fixture("child", "", "Standard", 1)
        .replace("<Fixture ", r#"<Fixture multipatch="parent" "#);
    for first in [true, false] {
        let file = scene(&if first {
            format!("{child}{parent}")
        } else {
            format!("{parent}{child}")
        });
        let plan = plan(&file).unwrap();
        let a = index(&plan, "parent");
        let b = index(&plan, "child");
        assert_eq!(b < a, first);
        let patch = |i: usize| single(&plan.nodes[i]);
        assert_eq!(patch(a).unwrap().address(), 1);
        assert!(patch(b).is_none());
        assert!(plan.nodes[b].warnings.contains(&Warning::Overlap(1)));
    }
}
