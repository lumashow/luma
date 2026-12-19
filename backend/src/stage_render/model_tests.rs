//! A venue's own GLB, from its bytes to the picture.

use glam::DVec3;
use luma_render::frame::EditorObject;
use luma_scene::venue::LocalTransform;
use sha2::{Digest, Sha256};

use super::*;
use crate::dispatch::{handlers::venues::create_venue, AppServices};
use crate::services::stage_ops::{Stage, StageError};
use crate::test_support::signed_in;

/// A one-metre red box standing on its origin, and as its child a green one
/// a metre and a half above it: a hierarchy and two materials.
fn two_boxes() -> Vec<u8> {
    let corners: Vec<u8> = (0..8_u8)
        .flat_map(|i| {
            let bit = |b: u8| f32::from((i >> b) & 1);
            [bit(0) - 0.5, bit(1), bit(2) - 0.5]
        })
        .flat_map(f32::to_le_bytes)
        .collect();
    let faces: Vec<u8> = [
        [0_u16, 4, 6, 2],
        [1, 3, 7, 5],
        [0, 1, 5, 4],
        [2, 6, 7, 3],
        [0, 2, 3, 1],
        [4, 5, 7, 6],
    ]
    .iter()
    .flat_map(|[a, b, c, d]| [a, b, c, a, c, d])
    .flat_map(|i| i.to_le_bytes())
    .collect();
    let material = |color: [f32; 3]| {
        let [r, g, b] = color;
        serde_json::json!({ "pbrMetallicRoughness":
            { "baseColorFactor": [r, g, b, 1.0], "metallicFactor": 0.0 } })
    };
    let mesh = |material: u8| {
        serde_json::json!({ "primitives":
            [{ "attributes": { "POSITION": 0 }, "indices": 1, "material": material }] })
    };
    let bin = [corners.as_slice(), faces.as_slice()].concat();
    let mut json = serde_json::to_vec(&serde_json::json!({
        "asset": { "version": "2.0" },
        "scene": 0,
        "scenes": [{ "nodes": [0] }],
        "nodes": [
            { "mesh": 0, "children": [1] },
            { "mesh": 1, "translation": [0.0, 1.5, 0.0] },
        ],
        "meshes": [mesh(0), mesh(1)],
        "materials": [material([0.8, 0.0, 0.0]), material([0.0, 0.8, 0.0])],
        "accessors": [
            { "bufferView": 0, "componentType": 5126, "type": "VEC3", "count": 8,
              "min": [-0.5, 0.0, -0.5], "max": [0.5, 1.0, 0.5] },
            { "bufferView": 1, "componentType": 5123, "type": "SCALAR", "count": 36 },
        ],
        "bufferViews": [
            { "buffer": 0, "byteOffset": 0, "byteLength": corners.len() },
            { "buffer": 0, "byteOffset": corners.len(), "byteLength": faces.len() },
        ],
        "buffers": [{ "byteLength": bin.len() }],
    }))
    .unwrap();
    json.resize(json.len().next_multiple_of(4), b' ');

    let word = |n: usize| u32::try_from(n).unwrap().to_le_bytes();
    let length = 12 + 8 + json.len() + 8 + bin.len();
    [
        b"glTF".as_slice(),
        &word(2),
        &word(length),
        &word(json.len()),
        b"JSON",
        &json,
        &word(bin.len()),
        b"BIN\0",
        &bin,
    ]
    .concat()
}

fn resources() -> PathBuf {
    crate::resources::source_resources_root().expect("the checkout's resources")
}

/// Where the test stands the model, in the room's Y-up frame.
const AT: DVec3 = DVec3::new(2.0, 0.0, 0.0);

/// A library in `directory` with [`two_boxes`] placed in its one venue, then
/// closed and opened again. Returns the venue and the piece.
async fn reopened(directory: &Path) -> (AppServices, String, String) {
    let services = signed_in(directory, resources()).await;
    let venue = create_venue(&services, "Room".into(), None).await.unwrap();
    let report = Stage::new(&services.db.0, &resources(), &venue.id)
        .place_model(
            services.venue_files(),
            "boxes.glb",
            two_boxes(),
            LocalTransform::new(AT, glam::DQuat::IDENTITY).unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(report.warnings, Vec::<String>::new());
    drop(services);
    let services = signed_in(directory, resources()).await;
    (services, venue.id, report.node_id)
}

async fn geometry(services: &AppServices, venue: &str) -> VenueGeometry {
    VenueGeometry::load(&services.db.0, services.venue_files(), &resources(), venue)
        .await
        .unwrap()
}

/// The frame the renderer is handed.
fn frame(geometry: &VenueGeometry) -> luma_render::frame::Frame {
    let (scene, definitions) = geometry.scene();
    let mut meshes = assets::Library::new(crate::resources::meshes_root(Some(&resources())));
    build_frame_at(
        &scene,
        &definitions,
        &|_, _| None,
        Moment::at(0.0),
        &mut meshes,
    )
    .unwrap()
}

/// The piece's draws in that frame.
fn draws(geometry: &VenueGeometry, piece: &str) -> Vec<luma_render::frame::Draw> {
    let object = Some(EditorObject::StagePiece(piece.into()));
    frame(geometry)
        .draws
        .into_iter()
        .filter(|draw| draw.editor_object == object)
        .collect()
}

#[tokio::test]
async fn a_placed_model_survives_a_reload_with_its_hierarchy_and_materials() {
    let directory = tempfile::tempdir().unwrap();
    let (services, venue, piece) = reopened(directory.path()).await;
    let hash = format!("{:x}", Sha256::digest(two_boxes()));
    let geometry = geometry(&services, &venue).await;
    assert!(geometry.venue.warnings().is_empty());
    assert_eq!(
        geometry.venue.pose(&piece).unwrap().catalog_ref,
        Some(format!("glb:{hash}"))
    );

    let drawn = draws(&geometry, &piece);
    let colors: Vec<[f32; 3]> = drawn
        .iter()
        .map(|d| d.material.base_color.to_array())
        .collect();
    assert_eq!(colors, [[0.8, 0.0, 0.0], [0.0, 0.8, 0.0]]);
    // The renderer's world is Z-up: the child stands above its parent, and
    // both where the piece was put.
    let [red, green] = [0, 1].map(|i| drawn[i].model.w_axis.truncate());
    assert!((red.x - AT.x as f32).abs() < 1e-5, "{red}");
    assert!(
        (green - red - Vec3::Z * 1.5).length() < 1e-5,
        "{red} {green}"
    );
    // Framed by the model's own box, not a stand-in.
    let (scene, definitions) = geometry.scene();
    assert!(scene.framing(&definitions).bounds().max.z >= 2.5);

    // Bytes that are gone cost the piece, not the frame.
    let file = services
        .venue_files()
        .resolve(&venue, &hash.parse().unwrap())
        .await
        .unwrap();
    let crate::sync::venue_files::Availability::Local(path) = file.availability else {
        panic!("the file was imported here");
    };
    std::fs::remove_file(path).unwrap();
    let without = self::geometry(&services, &venue).await;
    assert_eq!(without.pieces().len(), 1);
    assert!(draws(&without, &piece).is_empty());
}

/// An MVR placing [`two_boxes`] through a symbol three times, once mirrored,
/// beside a fixture nothing describes, a model the archive lacks, a group and
/// a copy scaled out of reach. `boxes` is the file the symbol names.
fn scene(boxes: Vec<u8>) -> Vec<u8> {
    let at =
        |x: i64, mm: i32| format!("<Matrix>{{{x},0,0}}{{0,1,0}}{{0,0,1}}{{{mm},0,0}}</Matrix>");
    let object = |uuid: &str, x: i64, mm: i32, geometry: &str| {
        let at = at(x, mm);
        format!(
            r#"<SceneObject uuid="{uuid}">{at}<Geometries>{geometry}</Geometries></SceneObject>"#
        )
    };
    let symbol = r#"<Symbol uuid="use" symdef="boxes"/>"#;
    let objects = [
        object("first", 1, 0, symbol),
        object("mirrored", -1, 3000, symbol),
        object("second", 1, 6000, symbol),
        object("absent", 1, 9000, r#"<Geometry3D fileName="gone.glb"/>"#),
        format!(r#"<Fixture uuid="unknown">{}</Fixture>"#, at(1, 12000)),
        r#"<GroupObject uuid="group"><ChildList/></GroupObject>"#.into(),
        object("huge", 10_000_000_000, 15000, symbol),
    ]
    .concat();
    let xml = format!(
        r#"<GeneralSceneDescription verMajor="1" verMinor="6"><Scene>
<AUXData><Symdef uuid="boxes"><ChildList><Geometry3D fileName="boxes.glb"/></ChildList></Symdef></AUXData>
<Layers><Layer uuid="layer"><ChildList>{objects}</ChildList></Layer></Layers></Scene></GeneralSceneDescription>"#
    );
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, bytes) in [
        ("GeneralSceneDescription.xml", xml.into_bytes()),
        ("boxes.glb", boxes),
    ] {
        zip.start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        std::io::Write::write_all(&mut zip, &bytes).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

/// Positive for a closed mesh whose triangles face outwards once placed.
fn volume(frame: &luma_render::frame::Frame, draw: &luma_render::frame::Draw) -> f32 {
    let mesh = &frame.meshes[draw.mesh];
    let corner = |i: u32| {
        draw.model
            .transform_point3(mesh.vertices[i as usize].position.into())
    };
    let origin = corner(mesh.indices[0]);
    let (triangles, _) = mesh.indices.as_chunks::<3>();
    triangles
        .iter()
        .map(|t| t.map(|i| corner(i) - origin))
        .map(|[a, b, c]| a.dot(b.cross(c)) / 6.0)
        .sum()
}

/// The object of an imported scene that `model` is.
fn object(model: &ModelRef) -> Option<&str> {
    match model {
        ModelRef::Object(object) => Some(object.uuid()),
        ModelRef::File(_) => None,
    }
}

#[tokio::test]
async fn an_imported_scene_draws_its_models_shared_and_facing_out() {
    let directory = tempfile::tempdir().unwrap();
    let services = signed_in(directory.path(), resources()).await;
    let imported = crate::services::mvr_venue::import(
        &services.db.0,
        services.venue_files(),
        "scene",
        scene(two_boxes()),
    )
    .await
    .unwrap();
    let venue = imported.venue.id;
    let geometry = self::geometry(&services, &venue).await;

    assert!(
        geometry.venue.warnings().is_empty(),
        "every object is known, what it draws or not"
    );
    assert!(geometry
        .models
        .iter()
        .any(|(key, model)| object(key) == Some("group") && model.is_none()));
    let pieces = geometry.pieces();
    let frame = frame(&geometry);
    let drawn = |uuid: &str| {
        let piece = pieces.iter().find(|piece| {
            matches!(&piece.geometry, scene_desc::Geometry::Model(model)
                if object(&model.source) == Some(uuid))
        });
        piece.map_or_else(Vec::new, |piece| {
            let object = Some(EditorObject::StagePiece(piece.id.clone()));
            let draws = frame.draws.iter();
            draws.filter(|draw| draw.editor_object == object).collect()
        })
    };
    let meshes = |uuid| -> Vec<usize> { drawn(uuid).iter().map(|draw| draw.mesh).collect() };
    assert_eq!(meshes("first").len(), 2);
    // Copies of one symbol are uploaded once; a mirrored one is wound apart.
    assert_eq!(meshes("first"), meshes("second"));
    assert_ne!(meshes("first"), meshes("mirrored"));
    for (i, uuid) in ["first", "mirrored", "second", "unknown"]
        .into_iter()
        .enumerate()
    {
        let draws = drawn(uuid);
        assert!(!draws.is_empty(), "no draws for case {i}");
        assert!(
            draws.iter().all(|draw| volume(&frame, draw) > 0.0),
            "inward faces in case {i}"
        );
    }
    // What has nothing to draw is no piece: not a group, nor a missing model.
    assert_eq!(pieces.len(), 4);
    // A light with no definition is drawn as the file has it and is a light
    // all the same: of the patch, and not of the set.
    let [light] = &geometry.fixtures[..] else {
        panic!("{:?}", geometry.fixtures);
    };
    assert_eq!(light.fixture_path, "");
    assert_eq!(light.footprint(), None);
    assert!(pieces.iter().any(|piece| piece.id == light.id));
    assert!(!geometry.venue.pose(&light.id).unwrap().is_set_piece());

    // Without a model of its own it is drawn as a stand-in.
    sqlx::query("UPDATE venue_nodes SET catalog_ref = NULL WHERE id = ?")
        .bind(&light.id)
        .execute(&services.db.0)
        .await
        .unwrap();
    let geometry = self::geometry(&services, &venue).await;
    assert_eq!(geometry.pieces().len(), 4);
    let object = Some(EditorObject::StagePiece(light.id.clone()));
    let frame = self::frame(&geometry);
    assert!(frame.draws.iter().any(|draw| draw.editor_object == object));
}

/// Whether loading the models of the `kept` objects of an imported [`scene`]
/// says that geometry was lost.
async fn lost(boxes: Vec<u8>, kept: &[&str]) -> bool {
    let directory = tempfile::tempdir().unwrap();
    let services = signed_in(directory.path(), resources()).await;
    let imported = crate::services::mvr_venue::import(
        &services.db.0,
        services.venue_files(),
        "scene",
        scene(boxes),
    )
    .await
    .unwrap();
    let geometry = geometry(&services, &imported.venue.id).await;
    let refs: Vec<ModelRef> = geometry
        .models
        .into_keys()
        .filter(|model| object(model).is_some_and(|uuid| kept.contains(&uuid)))
        .collect();
    assert_eq!(refs.len(), kept.len());
    load_models(services.venue_files(), &imported.venue.id, refs)
        .await
        .1
}

#[tokio::test]
async fn a_batch_says_when_it_loses_geometry() {
    let whole = ["first", "mirrored", "unknown", "group"];
    assert!(!lost(two_boxes(), &whole).await);
    assert!(lost(two_boxes(), &["first", "absent"]).await, "lacked");
    assert!(lost(two_boxes(), &["first", "huge"]).await, "out of reach");
    assert!(lost(b"not a model".to_vec(), &["first"]).await, "corrupt");

    let directory = tempfile::tempdir().unwrap();
    let services = signed_in(directory.path(), resources()).await;
    let venue = create_venue(&services, "Room".into(), None).await.unwrap();
    let gone = ModelRef::File(FileHash::of(b"never imported"));
    let (_, gone) = load_models(services.venue_files(), &venue.id, vec![gone]).await;
    assert!(gone, "no file");
}

#[tokio::test]
async fn bytes_that_are_not_a_model_are_refused_and_not_kept() {
    let directory = tempfile::tempdir().unwrap();
    let services = signed_in(directory.path(), resources()).await;
    let venue = create_venue(&services, "Room".into(), None).await.unwrap();
    let refused = Stage::new(&services.db.0, &resources(), &venue.id)
        .place_model(
            services.venue_files(),
            "notes.glb",
            b"not a model".to_vec(),
            LocalTransform::IDENTITY,
        )
        .await;
    assert!(
        matches!(refused, Err(StageError::Refused(_))),
        "{refused:?}"
    );
    assert_eq!(services.venue_files().list(&venue.id).await.unwrap(), []);
}

#[tokio::test]
#[ignore = "draws on a GPU, which CI's backend job does not have"]
async fn a_placed_model_is_in_the_picture() {
    let directory = tempfile::tempdir().unwrap();
    let (services, venue, _) = reopened(directory.path()).await;
    let mut geometry = geometry(&services, &venue).await;
    let shot = |geometry: &VenueGeometry| {
        let (scene, definitions) = geometry.scene();
        let shot = Shot {
            aim: Aim::Camera(Camera::looking_from(
                Vec3::new(4.5, -6.0, 2.5),
                Vec3::new(2.0, 0.0, 1.2),
                FOV_Y_DEG,
            )),
            booth: None,
            state: None,
            time: 0.0,
            size: (640, 480),
            lasers: Default::default(),
            lights: geometry.lights(),
        };
        let meshes = crate::resources::meshes_root(Some(&resources()));
        render_rgba(scene, definitions, shot, meshes).unwrap().0
    };
    // How many pixels lean to one channel, through the haze, and their mean row.
    let leaning = |rgba: &[u8], channel: usize| {
        let rows: Vec<usize> = rgba
            .chunks_exact(4)
            .enumerate()
            .filter(|(_, p)| {
                let other = p[(channel + 1) % 3].max(p[(channel + 2) % 3]);
                p[channel] > other.saturating_add(30)
            })
            .map(|(i, _)| i / 640)
            .collect();
        (rows.len(), rows.iter().sum::<usize>() / rows.len().max(1))
    };
    let after = shot(&geometry);
    geometry.models.clear();
    let before = shot(&geometry);
    let [(red, red_row), (green, green_row)] = [0, 1].map(|c| leaning(&after, c));
    assert!(red > leaning(&before, 0).0 + 500, "{red}");
    assert!(green > leaning(&before, 1).0 + 500, "{green}");
    assert!(green_row < red_row, "{green_row} {red_row}");
}
