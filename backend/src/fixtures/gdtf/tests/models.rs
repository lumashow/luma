//! The models a file brings, from its bytes to what the stage draws. The GLBs
//! are invented and written here.

use std::io::Cursor;

use luma_render::frame::{Draw, Frame};
use luma_render::scene_desc::{CameraPose, Fixture, PrimitiveState, RenderSettings, Scene};
use luma_scene::definition::Definition;
use luma_scene::environment::{VenueEnvironment, VenueHaze};
use serde_json::{json, Value};

use super::*;

/// One triangle whose corners reach a different length along each glTF axis,
/// so a swapped, flipped or unscaled axis moves one of them.
const TRIANGLE: [[f32; 3]; 3] = [[0.2, 0.0, 0.0], [0.0, 0.3, 0.0], [0.0, 0.0, 0.4]];

/// A GLB drawing [`TRIANGLE`] in `material` from each of `nodes` nodes.
pub(super) fn glb(material: &Value, nodes: usize) -> Vec<u8> {
    let mut bin: Vec<u8> = TRIANGLE
        .iter()
        .flatten()
        .flat_map(|v| v.to_le_bytes())
        .collect();
    let positions = bin.len();
    let mut png = Cursor::new(Vec::new());
    image::RgbaImage::from_pixel(2, 2, image::Rgba([10, 200, 30, 255]))
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    bin.extend(png.get_ref());
    let mut json = serde_json::to_vec(&json!({
        "asset": { "version": "2.0" },
        "scene": 0,
        "scenes": [{ "nodes": (0..nodes).collect::<Vec<_>>() }],
        "nodes": vec![json!({ "mesh": 0 }); nodes],
        "meshes": [{ "primitives": [{ "attributes": { "POSITION": 0 }, "material": 0 }] }],
        "materials": [material],
        "textures": [{ "source": 0 }],
        "images": [{ "bufferView": 1, "mimeType": "image/png" }],
        "accessors": [{ "bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3",
            "min": [0, 0, 0], "max": [0.2, 0.3, 0.4] }],
        "bufferViews": [
            { "buffer": 0, "byteLength": positions },
            { "buffer": 0, "byteOffset": positions, "byteLength": png.get_ref().len() },
        ],
        "buffers": [{ "byteLength": bin.len() }],
    }))
    .unwrap();
    json.resize(json.len().next_multiple_of(4), b' ');
    bin.resize(bin.len().next_multiple_of(4), 0);
    let word = |n: usize| u32::try_from(n).unwrap().to_le_bytes();
    [
        b"glTF".as_slice(),
        &word(2),
        &word(28 + json.len() + bin.len()),
        &word(json.len()),
        b"JSON",
        &json,
        &word(bin.len()),
        b"BIN\0",
        &bin,
    ]
    .concat()
}

/// A matte material of one grey, which tells the parts' draws apart.
pub(super) fn grey(shade: f32) -> Value {
    json!({ "pbrMetallicRoughness": { "baseColorFactor": [shade, shade, shade, 1],
        "metallicFactor": 0.25, "roughnessFactor": 0.75 } })
}

/// The head of [`super`], with a model on its base, yoke and head. `models` is
/// the XML of the three, and `glbs` what the archive holds.
fn moving(models: &str, glbs: &[(&str, Vec<u8>)]) -> FixtureDefinition {
    definition(&mut moving_file(models, glbs), "models", "Standard").unwrap()
}

fn moving_file(models: &str, glbs: &[(&str, Vec<u8>)]) -> File {
    let at = |p: DVec3| {
        format!(
            "{{1,0,0,{}}}{{0,1,0,{}}}{{0,0,1,{}}}{{0,0,0,1}}",
            p.x, p.y, p.z
        )
    };
    let xml = format!(
        r#"<GDTF DataVersion="1.2"><FixtureType Name="Probe"><Models>{models}</Models><Geometries>
<Geometry Name="Base" Model="Base"><Axis Name="Yoke" Model="Yoke" Position="{}"><Axis Name="Head" Model="Head" Position="{}">
<Beam Name="Beam" Position="{}"/>
</Axis></Axis></Geometry></Geometries><DMXModes>{}</DMXModes></FixtureType></GDTF>"#,
        at(YOKE),
        at(HEAD),
        at(LENS),
        mode("Standard", CHANNELS) + &mode("Extended", CHANNELS)
    );
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file("description.xml", SimpleFileOptions::default())
        .unwrap();
    zip.write_all(xml.as_bytes()).unwrap();
    for (path, bytes) in glbs {
        zip.start_file(*path, SimpleFileOptions::default()).unwrap();
        zip.write_all(bytes).unwrap();
    }
    File::read(&zip.finish().unwrap().into_inner()).unwrap()
}

const AT: [f32; 3] = [1.0, 2.0, 3.0];

/// The frame of `def` hung at [`AT`], turned to `position`, with the first
/// `lit` of its beams full on.
pub(super) fn frame(def: Definition, position: [f32; 2], lit: usize) -> Frame {
    let id = "fixture".to_owned();
    let mut render = RenderSettings::room(
        VenueEnvironment::outdoor(20.0),
        VenueHaze::default(),
        44.0,
        1.0,
    );
    render.show_grid = false;
    let scene = Scene {
        id: "models".into(),
        times: vec![0.0],
        camera: CameraPose {
            position: [0.0, 1.0, 5.0],
            target: [0.0; 3],
        },
        editing: false,
        aim_arrows: false,
        render,
        selected_fixture_ids: vec![],
        editor: Default::default(),
        fixtures: vec![Fixture {
            id: "f".into(),
            fixture_path: id.clone(),
            mode_name: "Standard".into(),
            pos: AT,
            rot: [0.0; 3],
            aim: [0.0; 2],
        }],
        pieces: vec![],
        state: (0..lit)
            .map(|beam| {
                let state = PrimitiveState {
                    dimmer: 1.0,
                    color: [1.0; 3],
                    strobe: 0.0,
                    position,
                    gobo: 0,
                    gobo_rotation: 0.0,
                };
                (format!("f:{beam}"), state)
            })
            .collect(),
    };
    luma_render::build_frame(
        &scene,
        &[(id, def)].into(),
        0.0,
        &mut luma_render::assets::Library::new(luma_scene::meshes_root()),
    )
    .unwrap()
}

/// What the stage draws of `def` in that [`frame`], and its corners.
fn drawn(def: &FixtureDefinition, position: [f32; 2]) -> (Vec<Draw>, Vec<[f32; 3]>) {
    let frame = frame(def.into(), position, 1);
    let draws: Vec<Draw> = frame
        .draws
        .into_iter()
        .filter(|d| d.editor_object.is_some())
        .collect();
    let corners = draws
        .iter()
        .flat_map(|d| {
            frame.meshes[d.mesh]
                .vertices
                .iter()
                .map(|v| d.model.transform_point3(v.position.into()).to_array())
        })
        .collect();
    (draws, corners)
}

const SIZED: &str = r#"<Model Name="Base" File="base" Length="0.4" Width="0.4" Height="0.9"/>
<Model Name="Yoke" File="yoke"/><Model Name="Head" File="head" Length="0.1" Width="0.2" Height="0.3"/>"#;

/// Every corner of every model is where the file's own chain puts it: glTF's
/// Y-up turned into the geometry's Z-up, scaled to the declared size, then
/// carried by the axes above it. Its material comes with it.
#[test]
fn models_are_drawn_on_their_geometries_and_ride_the_joints() {
    let mut textured = grey(0.5);
    textured["pbrMetallicRoughness"]["baseColorTexture"] = json!({ "index": 0 });
    let def = moving(
        SIZED,
        &[
            ("models/gltf/base.glb", glb(&grey(0.1), 1)),
            ("models/gltf/yoke.glb", glb(&grey(0.2), 1)),
            ("models/gltf/head.glb", glb(&textured, 1)),
        ],
    );
    let notes = &def.library.as_ref().unwrap().import.as_ref().unwrap().notes;
    assert!(
        !notes.iter().any(|n| matches!(n, Note::Undrawn { .. })),
        "{notes:?}"
    );

    // Shade, declared size over [`TRIANGLE`]'s extent in GDTF axes, joints.
    let parts = [
        (0.1, DVec3::new(2.0, 1.0, 3.0), 0),
        (0.2, DVec3::ONE, 1),
        (0.5, DVec3::new(0.5, 0.5, 1.0), 2),
    ];
    for [pan, tilt] in [[0.0, 0.0], [40.0, 25.0], [-110.0, -60.0_f32]] {
        let (draws, _) = drawn(&def, [pan, tilt]);
        assert_eq!(draws.len(), 4, "three models and the lens");
        let pan =
            DMat4::from_translation(YOKE) * DMat4::from_rotation_z(f64::from(pan).to_radians());
        // GDTF leans the other way from Luma.
        let tilt =
            DMat4::from_translation(HEAD) * DMat4::from_rotation_x(-f64::from(tilt).to_radians());
        for (shade, scale, joints) in parts {
            let draw = draws
                .iter()
                .find(|d| (d.material.base_color.x - shade).abs() < 1e-6)
                .unwrap();
            assert_eq!(
                (draw.material.metallic, draw.material.roughness),
                (0.25, 0.75)
            );
            assert_eq!(draw.textures.base_color.is_some(), joints == 2);
            let chain = [DMat4::IDENTITY, pan, pan * tilt][joints];
            for [x, y, z] in TRIANGLE {
                let own = DVec3::new(x.into(), (-z).into(), y.into()) * scale;
                // Hung straight, the stage's axes are GDTF's, from the pivot.
                let at = coords::world_from_data(AT.into()).as_dvec3();
                let want = chain.transform_point3(own) - (YOKE + HEAD) + at;
                let got = draw.model.transform_point3(Vec3::new(x, y, z)).as_dvec3();
                assert!(got.distance(want) < 1e-4, "{shade}: {got} for {want}");
            }
        }
    }
}

/// A model that stands proud of the base plate does not move the mount.
#[test]
fn an_imported_fixture_is_mounted_by_its_base_plate() {
    let def = moving(SIZED, &[("models/gltf/base.glb", glb(&grey(0.1), 1))]);
    let scene = Definition::from(&def);
    let standoff = luma_scene::catalog::clamp_standoff(&scene, |_| None);
    assert!((standoff - 0.4).abs() < 1e-6, "{standoff}");
    // The base model reaches 0.9 above the plate, and is inside the box.
    let (_, top) = scene.built_bounds().unwrap();
    assert!((top.y - 1.3).abs() < 1e-4, "{top}");
}

#[test]
fn a_model_that_cannot_be_drawn_keeps_its_note_and_the_lens() {
    let lens_only = |model: &str, path: &str, bytes: Vec<u8>| {
        let def = moving(model, &[(path, bytes)]);
        let import = def.library.as_ref().unwrap().import.as_ref().unwrap();
        assert!(
            import.notes.contains(&Note::Undrawn {
                node: 1,
                geometry: "Base".into(),
                model: "Base".into(),
            }),
            "{model} {path}: {:?}",
            import.notes
        );
        assert_eq!(drawn(&def, [0.0; 2]).0.len(), 1, "{model} {path}");
    };
    let plain = r#"<Model Name="Base" File="m"/>"#;
    let whole = glb(&grey(0.1), 1);
    lens_only(plain, "models/gltf/other.glb", whole.clone());
    lens_only(plain, "models/3ds/m.3ds", whole.clone());
    lens_only(plain, "models/gltf/m.glb", b"not a model".to_vec());
    // More parts than a fixture may draw.
    lens_only(plain, "models/gltf/m.glb", glb(&grey(0.1), 5000));
    // Below a micrometre, keep the authored size. Scaling to the declared
    // length here would overflow the normal transform.
    let tiny = r#"<Model Name="Base" File="m" Length="1e-22"/>"#;
    let def = moving(tiny, &[("models/gltf/m.glb", whole.clone())]);
    let import = def.library.as_ref().unwrap().import.as_ref().unwrap();
    assert_eq!(import.drawn.models[0].local.x_axis.length(), 1.0);
    // A declared size that would fling its corners away.
    let huge = r#"<Model Name="Base" File="m" Length="1e30"/>"#;
    lens_only(huge, "models/gltf/m.glb", whole);
}

#[test]
fn modes_share_the_mesh_and_each_reports_its_omissions() {
    let mut glass = grey(0.1);
    glass["alphaMode"] = json!("BLEND");
    glass["pbrMetallicRoughness"]["baseColorFactor"][3] = json!(0.5);
    let mut file = moving_file(SIZED, &[("models/gltf/base.glb", glb(&glass, 1))]);
    let [a, b] = ["Standard", "Extended"].map(|mode| {
        let def = definition(&mut file, "models", mode).unwrap();
        let import = def.library.as_ref().unwrap().import.as_ref().unwrap();
        assert!(import.notes.contains(&Note::Omitted {
            model: "Base".into(),
            what: "transparency".into(),
        }));
        let model = &import.drawn.models[0];
        (model.glb.clone(), model.asset.clone())
    });
    assert!(Arc::ptr_eq(&a.0, &b.0));
    assert_eq!(a.1, b.1);
}

#[test]
fn a_file_is_weighed_by_its_meshes_and_pixels_once_for_all_its_modes() {
    let weigh = |material: &Value| {
        let mut file = moving_file(SIZED, &[("models/gltf/base.glb", glb(material, 1))]);
        let modes = ["Standard", "Extended"].map(|m| definition(&mut file, "models", m).unwrap());
        let mut counted = BTreeSet::new();
        let first = held(&modes[0], &mut counted);
        let second = held(&modes[1], &mut counted);
        let separate = held(&modes[1], &mut BTreeSet::new());
        assert!(second > 0, "the second mode has its own channels");
        // A texture can add a note to each mode. Isolate the bytes saved
        // by sharing just the model, in either order.
        let shared = separate - second;
        assert_eq!(shared, first - held(&modes[0], &mut counted));
        shared
    };
    let plain = grey(0.1);
    let mut textured = plain.clone();
    textured["pbrMetallicRoughness"]["baseColorTexture"] = json!({ "index": 0 });
    assert!(weigh(&plain) >= TRIANGLE.len() * size_of::<luma_scene::mesh::Vertex>());
    // Two pixels by two, decoded.
    assert_eq!(weigh(&textured), weigh(&plain) + 2 * 2 * 4);
}
