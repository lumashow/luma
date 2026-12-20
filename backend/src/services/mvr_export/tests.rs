use std::f64::consts::FRAC_PI_2;
use std::io::Cursor;

use glam::{DQuat, Vec3};
use luma_render::materials::ALUMINIUM;
use luma_scene::catalog::face_set_from_bits;
use luma_scene::patch::Footprint;
use luma_scene::truss::{Procedural, BRACE_DIAMETER_M};
use luma_scene::venue::{Edge, LocalTransform, FLOOR_SOCKET, RIG_SOCKET};

use uuid::Uuid;

use super::*;
use crate::database::local::venue_access::Write;
use crate::database::local::venue_graph as graph_db;
use crate::dispatch::{handlers::venues::create_venue, AppServices};
use crate::mvr_import::{plan, tests::archive, tests::head, Node, Plan, Warning as Lost};
use crate::services::fixture_create::{self, ModelNumbering, Naming, NewFixture};
use crate::storage::StorageRoot;
use crate::sync::fake_storage::FakeStorage;
use crate::sync::triggers::Attribution;
use crate::test_support::signed_in;

const SPEAKER: &str = "stage_lab/speaker_dbr15.glb";
/// Stands for a venue's GLB: export copies the bytes and does not decode them.
const BOXES: &[u8] = b"a venue's own GLB";

fn resources() -> PathBuf {
    crate::resources::source_resources_root().expect("the checkout's resources")
}

async fn write<'a>(services: &'a AppServices, venue: &'a str) -> VenueAccess<'a, Write> {
    VenueAccess::<Write>::write(&services.db.0, VenueResource::Venue(venue))
        .await
        .unwrap()
}

async fn root(access: &mut VenueAccess<'_, Write>) -> String {
    graph_db::root_id(access).await.unwrap().unwrap()
}

async fn set(access: &mut VenueAccess<'_, Write>, node: &str, params: &[(&str, f64)]) {
    let params = params
        .iter()
        .map(|(k, v)| ((*k).into(), Some(*v)))
        .collect();
    graph_db::set_params(access, node, &params).await.unwrap();
}

/// A transform with every axis turned, so a swapped or mirrored one shows.
fn askew(at: [f64; 3]) -> LocalTransform {
    let turn = DQuat::from_euler(glam::EulerRot::XYZ, 0.3, -0.8, 1.9);
    LocalTransform::new(DVec3::from(at), turn).unwrap()
}

async fn import(services: &AppServices, venue: &str, media_type: &str, bytes: &[u8]) -> FileHash {
    services
        .venue_files()
        .import(
            venue,
            "file",
            media_type,
            Cursor::new(bytes.to_vec()),
            Attribution::PERSON,
        )
        .await
        .unwrap()
        .hash
}

async fn patch(
    services: &AppServices,
    venue: &str,
    path: &str,
    footprint: Option<Footprint>,
    placement: impl FnOnce(String) -> Edge,
) -> String {
    let mut access = write(services, venue).await;
    let placement = placement(root(&mut access).await);
    let row = fixture_create::create(
        &mut access,
        &mut ModelNumbering::default(),
        NewFixture {
            manufacturer: "Synthetic",
            model: "Probe",
            mode_name: "Standard",
            fixture_path: path,
            catalog_ref: Some(path),
            channels: 5,
            footprint,
            pinned: true,
            name: Naming::Minted(None),
            placement,
        },
    )
    .await
    .unwrap();
    access.commit().await.unwrap();
    row.id
}

async fn stand(
    services: &AppServices,
    venue: &str,
    kind: &str,
    catalog_ref: &str,
    placement: impl FnOnce(String) -> Edge,
) -> String {
    let id = Uuid::new_v4().to_string();
    let mut access = write(services, venue).await;
    let placement = placement(root(&mut access).await);
    graph_db::insert_node_with_id(
        &mut access,
        &id,
        kind,
        Some(catalog_ref),
        None,
        Some(&placement),
    )
    .await
    .unwrap();
    access.commit().await.unwrap();
    id
}

async fn export_of(
    services: &AppServices,
    venue: &str,
    allow: bool,
) -> Result<Export, ExportError> {
    export(
        &services.db.0,
        services.venue_files(),
        &resources(),
        venue,
        allow,
    )
    .await
}

#[tokio::test]
async fn a_rig_reads_back_where_it_stood_with_its_patch_and_files() {
    let directory = tempfile::tempdir().unwrap();
    let services = signed_in(directory.path(), resources()).await;
    let venue = create_venue(&services, "Room".into(), None)
        .await
        .unwrap()
        .id;

    let gdtf = head();
    let hash = import(&services, &venue, imported::MEDIA_TYPE, &gdtf).await;
    let path = imported::fixture_path(&venue, &hash, "Standard");
    let hung = patch(&services, &venue, &path, Footprint::new(2, 17, 5), |root| {
        Edge::mated(root, "clamp", RIG_SOCKET, 0.7)
    })
    .await;
    let boxes = import(&services, &venue, "model/gltf-binary", BOXES).await;
    let model = stand(
        &services,
        &venue,
        "piece",
        &format!("glb:{boxes}"),
        |root| Edge::free(root, askew([4.0, 0.5, -1.0])),
    )
    .await;
    let free = patch(&services, &venue, &path, Footprint::new(1, 100, 5), |_| {
        Edge::free(model.clone(), askew([-2.0, 1.5, 3.0]))
    })
    .await;
    // On a light that is aimed, which turns nothing it carries.
    let carried = patch(&services, &venue, &path, Footprint::new(1, 200, 5), |_| {
        Edge::free(hung.clone(), askew([0.2, -0.6, 0.1]))
    })
    .await;
    let speakers = stand(&services, &venue, "array", SPEAKER, |root| {
        Edge::mated(root, "mount", FLOOR_SOCKET, FRAC_PI_2)
    })
    .await;
    let mut access = write(&services, &venue).await;
    set(
        &mut access,
        &hung,
        &[("u", -1.0), ("v", 3.0), ("trim", 6.5), ("tilt", 0.4)],
    )
    .await;
    set(
        &mut access,
        &speakers,
        &[("count", 2.0), ("span", 4.0), ("u", 1.0), ("v", -2.0)],
    )
    .await;
    let solved = venue_graph::resolved(&mut access, &resources())
        .await
        .unwrap();
    access.commit().await.unwrap();

    let Export { mvr, omitted } = export_of(&services, &venue, false).await.unwrap();
    assert_eq!(omitted, []);
    let again = export_of(&services, &venue, false).await.unwrap().mvr;
    assert_eq!(mvr.bytes(), again.bytes());

    let plan = plan(&mvr).unwrap();
    assert_eq!(plan.nodes.len(), 7);
    assert_eq!(plan.nodes[0].object.name, "Room");
    assert_eq!(
        solved.pose(&free).unwrap().parent.as_ref(),
        Some(&model),
        "a fixture under a turned parent"
    );
    let node = |id: &str| {
        let uuid = across(&venue, id);
        plan.nodes.iter().find(|n| n.object.uuid == uuid).unwrap()
    };

    // What is held by its transform is in what it is held to, and what is mated
    // to the room stands in the layer.
    for (id, parent) in [
        (&free, &across(&venue, &model)),
        (&carried, &across(&venue, &hung)),
        (&hung, &venue),
        (&model, &venue),
    ] {
        let parent_of = |n: &crate::mvr_import::Node| n.object.parent.map(|p| &plan.nodes[p]);
        let inside = parent_of(node(id)).unwrap();
        assert_eq!(&inside.object.uuid, parent, "{id}");
    }
    for (id, universe, address) in [(&hung, 2, 17), (&free, 1, 100), (&carried, 1, 200)] {
        let read = node(id);
        assert!(read.warnings.is_empty());
        assert!(read.object.fixture_id.is_some());
        let world = solved.pose(id).unwrap().world;
        let stood = standing(&plan, read);
        assert!(
            stood.abs_diff_eq(world, 1e-9),
            "{id}: {stood} is not {world}"
        );
        let fixture = read.fixture.as_ref().unwrap();
        assert_eq!(
            fixture.patch,
            Footprint::new(universe, address, 5).map(Into::into)
        );
        assert_eq!(
            fixture.definition,
            Some(format!("{hash}/Standard")),
            "the mode and the file's bytes"
        );
    }
    // Files go out under the names they came with, which here is one name.
    assert_eq!(mvr.file("file.gdtf").unwrap(), gdtf);

    for (id, file, bytes) in [
        (model.clone(), "file.glb", BOXES.to_vec()),
        (
            format!("{speakers}#1"),
            "speaker_dbr15.glb",
            std::fs::read(crate::resources::meshes_root(Some(&resources())).join(SPEAKER)).unwrap(),
        ),
    ] {
        let read = node(&id);
        assert_eq!(mvr.file(file).unwrap(), bytes);
        let world = solved.pose(&id).unwrap().world;
        for vertex in [DVec3::ZERO, DVec3::X, DVec3::Y, DVec3::Z] {
            let drawn = model_point(&plan, read, vertex);
            assert!(
                drawn.abs_diff_eq(world.transform_point3(vertex), 1e-9),
                "{id}: {vertex} is drawn at {drawn}"
            );
        }
    }
}

// glTF uses metres and Y-up. MVR uses millimetres and Z-up.
fn model_point(plan: &Plan, node: &Node<'_>, at: DVec3) -> DVec3 {
    let in_mvr = DVec3::new(at.x, -at.z, at.y) * 1000.0;
    standing(plan, node).transform_point3(node.from_mvr.transform_point3(in_mvr))
}

/// Where a planned node stands in the room, up its chain of parents.
fn standing(plan: &Plan, node: &Node<'_>) -> DMat4 {
    let local = node.local.matrix();
    let parent = node.object.parent;
    parent.map_or(local, |p| standing(plan, &plan.nodes[p]) * local)
}

#[tokio::test]
async fn generated_truss_reads_back_as_the_mesh_the_stage_draws() {
    let directory = tempfile::tempdir().unwrap();
    let services = signed_in(directory.path(), resources()).await;
    let venue = create_venue(&services, "Room".into(), None)
        .await
        .unwrap()
        .id;
    let at = |at| move |root| Edge::free(root, askew(at));
    let run = "truss/straight";
    let long = stand(&services, &venue, "run", run, at([1.0, 4.0, -2.0])).await;
    let twin = stand(&services, &venue, "run", run, at([-3.0, 2.0, 0.5])).await;
    let corner = stand(&services, &venue, "piece", "truss/corner", at([2.0; 3])).await;
    let hinge = stand(&services, &venue, "piece", "truss/hinge", at([-2.0; 3])).await;
    let hash = import(&services, &venue, imported::MEDIA_TYPE, &head()).await;
    let hung = patch(
        &services,
        &venue,
        &imported::fixture_path(&venue, &hash, "Standard"),
        Some(Footprint::new(1, 100, 5).unwrap()),
        |_| Edge::free(long.clone(), askew([0.5, -0.4, 0.0])),
    )
    .await;
    let mut access = write(&services, &venue).await;
    // 4.2 m is built as 4 m, so it is the same mesh as its twin.
    set(&mut access, &long, &[("span", 4.2)]).await;
    set(&mut access, &twin, &[("span", 4.0)]).await;
    set(&mut access, &corner, &[("faces", 21.0)]).await;
    set(&mut access, &hinge, &[("angle", 35.0)]).await;
    let solved = venue_graph::resolved(&mut access, &resources())
        .await
        .unwrap();
    access.commit().await.unwrap();

    let Export { mvr, omitted } = export_of(&services, &venue, false).await.unwrap();
    assert_eq!(omitted, []);
    let again = export_of(&services, &venue, false).await.unwrap().mvr;
    assert_eq!(mvr.bytes(), again.bytes());

    let plan = plan(&mvr).unwrap();
    let node = |id: &str| {
        let uuid = across(&venue, id);
        plan.nodes.iter().find(|n| n.object.uuid == uuid).unwrap()
    };
    let fixture = node(&hung);
    let patched = &fixture.fixture.as_ref().unwrap().patch;
    assert_eq!(patched, &Footprint::new(1, 100, 5).map(Into::into));
    let stood = solved.pose(&hung).unwrap().world;
    assert!(standing(&plan, fixture).abs_diff_eq(stood, 1e-9));

    let file = |id: &str| {
        let [geometry] = &node(id).object.geometry[..] else {
            panic!("one model")
        };
        assert_eq!(geometry.matrix, luma_mvr::Matrix::default());
        let luma_mvr::Source::File(name) = &geometry.source else {
            panic!("a GLB")
        };
        name
    };
    assert_eq!(
        file(&long),
        file(&twin),
        "trusses of one length share a file"
    );
    let straight = Procedural::Truss { span: 4.0 };
    let faces = face_set_from_bits(21.0);
    for (id, part) in [
        (&long, straight),
        (&twin, straight),
        (&corner, Procedural::Corner { faces }),
        (&hinge, Procedural::Hinge { angle: 35.0 }),
    ] {
        let import = luma_scene::mesh::import::from_slice(&mvr.file(file(id)).unwrap()).unwrap();
        assert!(import.omitted.is_empty(), "{:?}", import.omitted);
        let [read] = &import.glb.primitives[..] else {
            panic!("one primitive");
        };
        let mesh = part.mesh();
        assert_eq!(read.indices, mesh.indices);
        assert_eq!(read.vertices.len(), mesh.vertices.len());
        let world = solved.pose(id).unwrap().world;
        let placed = node(id);
        for (read, built) in read.vertices.iter().zip(mesh.vertices.iter()) {
            assert_eq!(read.position, built.position);
            assert!(Vec3::from(read.normal).abs_diff_eq(built.normal.into(), 1e-6));
            let at = Vec3::from(read.position).as_dvec3();
            let drawn = model_point(&plan, placed, at);
            assert!(drawn.abs_diff_eq(world.transform_point3(at), 1e-9));
        }
        assert_eq!(read.material.base_color, ALUMINIUM.base_color);
        assert_eq!(read.material.metallic, ALUMINIUM.metallic);
        assert_eq!(read.material.roughness, ALUMINIUM.roughness);
        if id == &long {
            let (lo, hi) = import.glb.bounds();
            // A brace's cut end leans past the plate by less than its radius.
            let past = |x: f32| (0.0..BRACE_DIAMETER_M / 2.0).contains(&(x - 2.0));
            assert!(past(hi.x) && past(-lo.x), "{lo} to {hi}");
        }
    }
}

#[tokio::test]
async fn what_cannot_be_written_is_refused_until_the_caller_accepts_it() {
    let directory = tempfile::tempdir().unwrap();
    let services = signed_in(directory.path(), resources()).await;
    let venue = create_venue(&services, "Room".into(), None)
        .await
        .unwrap()
        .id;
    let floor = |root| Edge::free(root, askew([1.0, 0.0, 1.0]));
    let library = patch(
        &services,
        &venue,
        "lib:chauvet/slimpar-64",
        Footprint::new(1, 1, 4),
        floor,
    )
    .await;
    let booth = stand(&services, &venue, "piece", "assembly/dj_booth", floor).await;
    let absent = FileHash::of(b"never imported");
    let lost = stand(&services, &venue, "piece", &format!("glb:{absent}"), floor).await;
    let kept = stand(&services, &venue, "piece", SPEAKER, floor).await;

    let Err(ExportError::Omits(refused)) = export_of(&services, &venue, false).await else {
        panic!("a lossy export needs to be asked for");
    };
    let why = |id: &str| &refused.iter().find(|o| o.node == id).unwrap().why;
    assert_eq!(refused.len(), 3);
    assert_eq!(why(&library), &Why::NoGdtf);
    assert_eq!(why(&booth), &Why::NoModel);
    assert!(matches!(why(&lost), Why::Unreadable(_)));

    let accepted = export_of(&services, &venue, true).await.unwrap();
    assert_eq!(accepted.omitted, refused);
    let written: Vec<_> = accepted.mvr.objects().iter().map(|o| &o.uuid).collect();
    assert_eq!(written.len(), 2, "the layer and the speaker");
    assert_eq!(written[1], &across(&venue, &kept));
}

/// A point left out takes the links to it along, and stands in the list. What
/// was put under a point that is written goes beside it.
#[tokio::test]
async fn no_light_names_a_focus_point_that_is_not_in_the_file() {
    let directory = tempfile::tempdir().unwrap();
    let services = signed_in(directory.path(), resources()).await;
    let venue = create_venue(&services, "Room".into(), None)
        .await
        .unwrap()
        .id;
    let file = imported::test_file("Probe", &[("Standard", 5)]);
    let hash = import(&services, &venue, imported::MEDIA_TYPE, &file).await;
    let path = imported::fixture_path(&venue, &hash, "Standard");
    let floor = |root| Edge::free(root, askew([1.0, 0.0, 1.0]));
    let absent = FileHash::of(b"never imported");
    let lost = stand(&services, &venue, "piece", &format!("glb:{absent}"), floor).await;
    let kept = stand(&services, &venue, "piece", SPEAKER, floor).await;
    let under = |_| Edge::free(&kept, askew([0.0, 2.0, 0.0]));
    let one = patch(&services, &venue, &path, None, under).await;
    let two = patch(&services, &venue, &path, None, floor).await;
    let mut access = write(&services, &venue).await;
    for (light, point) in [(&one, &lost), (&two, &kept)] {
        graph_db::set_role(&mut access, point, Some(NodeRole::FocusPoint))
            .await
            .unwrap();
        graph_db::set_focus(&mut access, light, Some(point))
            .await
            .unwrap();
    }
    access.commit().await.unwrap();

    let export = export_of(&services, &venue, true).await.unwrap();
    let omitted: Vec<_> = export.omitted.iter().map(|o| &o.node).collect();
    assert_eq!(omitted, [&lost]);
    let objects = export.mvr.objects();
    let of = |id: &str| {
        let uuid = across(&venue, id);
        objects.iter().find(|o| o.uuid == uuid).unwrap()
    };
    assert_eq!(of(&one).focus, None);
    assert_eq!(of(&two).focus, Some(across(&venue, &kept)));
    assert_eq!(of(&one).parent, of(&kept).parent);
}

#[tokio::test]
async fn a_fixture_in_universe_0_is_left_out_by_name() {
    let directory = tempfile::tempdir().unwrap();
    let services = signed_in(directory.path(), resources()).await;
    let venue = create_venue(&services, "Room".into(), None)
        .await
        .unwrap()
        .id;
    let hash = import(&services, &venue, imported::MEDIA_TYPE, &head()).await;
    let path = imported::fixture_path(&venue, &hash, "Standard");
    let light = patch(&services, &venue, &path, Footprint::new(0, 1, 5), |root| {
        Edge::mated(root, "clamp", RIG_SOCKET, 0.0)
    })
    .await;
    let root = resources();
    let export = |omit| export(&services.db.0, services.venue_files(), &root, &venue, omit);
    let Err(ExportError::Omits(omitted)) = export(false).await else {
        panic!("a fixture was written at an address MVR does not have");
    };
    assert_eq!(omitted[0].node, light);
    assert!(matches!(&omitted[0].why, Why::Unreadable(why) if why.contains("universe 0")));
    assert_eq!(export(true).await.unwrap().omitted.len(), 1);
}

/// What the file says of where a fixture hangs is needed to place it, and here
/// the file is on another device until the export asks for it.
#[tokio::test]
async fn a_fixture_hangs_from_its_clamp_though_its_file_was_still_to_come() {
    let directory = tempfile::tempdir().unwrap();
    let services = signed_in(directory.path(), resources()).await;
    let venue = create_venue(&services, "Room".into(), None)
        .await
        .unwrap()
        .id;
    let gdtf = head();
    let hash = import(&services, &venue, imported::MEDIA_TYPE, &gdtf).await;
    let hung = patch(
        &services,
        &venue,
        &imported::fixture_path(&venue, &hash, "Standard"),
        Footprint::new(1, 1, 5),
        |root| Edge::mated(root, "clamp", RIG_SOCKET, 0.0),
    )
    .await;

    let storage = FakeStorage::start(None).await;
    let object = format!("venue-files/{venue}/{hash}");
    storage.put(&object, &gdtf);
    sqlx::query("UPDATE venue_files SET storage_path = ?")
        .bind(&object)
        .execute(&services.db.0)
        .await
        .unwrap();
    let root = StorageRoot::from_path(directory.path().to_owned());
    std::fs::remove_file(root.venue_files_dir().join(&venue).join(hash.as_str())).unwrap();
    let files = VenueFiles::new(services.db.0.clone(), services.state_pool().clone(), &root)
        .with_remote(storage.url.clone());
    let resources = resources();
    let export = || export(&services.db.0, &files, &resources, &venue, false);

    // It could be had a moment later, when the fixture is already placed.
    storage.refuse("GET", 503);
    let Err(ExportError::Omits(omitted)) = export().await else {
        panic!("a fixture whose file did not come was written");
    };
    assert!(matches!(omitted[0].why, Why::Unreadable(_)));

    let mvr = export().await.unwrap().mvr;
    let mut access = write(&services, &venue).await;
    let solved = venue_graph::resolved(&mut access, &resources)
        .await
        .unwrap();
    let plan = plan(&mvr).unwrap();
    let (read, world) = (
        plan.nodes[1].local.matrix(),
        solved.pose(&hung).unwrap().world,
    );
    assert!(read.abs_diff_eq(world, 1e-9), "{read} is not {world}");
}

#[tokio::test]
async fn a_fixture_with_no_channels_is_written_unpatched() {
    let directory = tempfile::tempdir().unwrap();
    let services = signed_in(directory.path(), resources()).await;
    let venue = create_venue(&services, "Room".into(), None)
        .await
        .unwrap()
        .id;
    let xml = r#"<GDTF DataVersion="1.2"><FixtureType Name="Lamp" Manufacturer="Synthetic">
<Geometries><Geometry Name="Base"><Beam Name="Beam"/></Geometry></Geometries>
<DMXModes><DMXMode Name="Mains" Geometry="Base"><DMXChannels/></DMXMode></DMXModes>
</FixtureType></GDTF>"#;
    let gdtf = archive(&[("description.xml", xml.as_bytes())]);
    let hash = import(&services, &venue, imported::MEDIA_TYPE, &gdtf).await;
    let path = imported::fixture_path(&venue, &hash, "Mains");
    patch(&services, &venue, &path, None, |root| {
        Edge::free(root, askew([1.0, 2.0, 3.0]))
    })
    .await;

    let mvr = export_of(&services, &venue, false).await.unwrap().mvr;
    let plan = plan(&mvr).unwrap();
    assert_eq!(plan.nodes[1].object.addresses, []);
    assert_eq!(plan.nodes[1].warnings, [Lost::Unpatched]);
}

#[tokio::test]
async fn files_of_one_name_are_told_apart_and_keep_it_where_they_can() {
    let directory = tempfile::tempdir().unwrap();
    let services = signed_in(directory.path(), resources()).await;
    let venue = create_venue(&services, "Room".into(), None)
        .await
        .unwrap()
        .id;
    let floor = |root| Edge::free(root, LocalTransform::IDENTITY);
    let mut stood = Vec::new();
    for (name, bytes) in [
        ("Deck.glb", b"one".to_vec()),
        ("deck.GLB", b"two".to_vec()),
        ("a:b?.glb", b"three".to_vec()),
        ("plain", b"four".to_vec()),
    ] {
        let file = services.venue_files().import(
            &venue,
            name,
            "model/gltf-binary",
            Cursor::new(bytes.clone()),
            Attribution::PERSON,
        );
        let hash = file.await.unwrap().hash;
        let node = stand(&services, &venue, "piece", &format!("glb:{hash}"), floor).await;
        stood.push((node, bytes));
    }
    let mvr = export_of(&services, &venue, false).await.unwrap().mvr;
    let mut names = Vec::new();
    for (node, bytes) in &stood {
        let uuid = across(&venue, node);
        let object = mvr.objects().iter().find(|o| o.uuid == uuid).unwrap();
        let luma_mvr::Source::File(name) = &object.geometry[0].source else {
            panic!("a GLB")
        };
        assert_eq!(&mvr.file(name).unwrap(), bytes);
        names.push(name.to_lowercase());
    }
    names[..2].sort();
    assert_eq!(names, ["deck 2.glb", "deck.glb", "a_b_.glb", "plain.glb"]);
}

#[test]
fn a_sample_venue_gets_a_stable_layer_even_with_a_readable_key() {
    let file = |id| Mvr::new(&layers(vec![], id, "Sample".into()), &[], &BTreeMap::new()).unwrap();
    let first = file("venue-main");
    assert_eq!(first.bytes(), file("venue-main").bytes());
    assert_ne!(
        first.objects()[0].uuid,
        file("venue-side").objects()[0].uuid
    );
}
