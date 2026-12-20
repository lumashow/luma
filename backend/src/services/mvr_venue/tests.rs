use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;

use glam::{DAffine3, DMat4, DQuat, DVec3, Vec3};
use luma_render::scene_desc::Geometry;
use luma_scene::asset::Dimension;
use luma_scene::definition::LinkError;
use luma_scene::mesh::export::glb;
use luma_scene::mesh::{box_mesh, import as mesh_import, Material};
use luma_scene::patch::Footprint;
use luma_scene::venue::LocalTransform;
use serde_json::json;
use zip::write::SimpleFileOptions;
use zip::ZipWriter;

use super::*;
use crate::database::local::fixtures as fixtures_db;
use crate::database::local::venue_access::{Read, VenueAccess, VenueResource, Write as Writes};
use crate::dispatch::AppServices;
use crate::services::stage_ops::{Frame, Stage, StageError};
use crate::services::{mvr_export, patch as patch_service};
use crate::stage_render::VenueGeometry;
use crate::test_support::TEST_OWNER;

/// The UUID in [`rig`] of the object called `name`.
fn uuid(name: &str) -> String {
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&Sha256::digest(name)[..16]);
    let uuid = uuid::Builder::from_random_bytes(bytes).into_uuid();
    uuid.to_string()
}

fn at(x: f64, y: f64, z: f64) -> String {
    format!("<Matrix>{{1,0,0}}{{0,1,0}}{{0,0,1}}{{{x},{y},{z}}}</Matrix>")
}

/// An element with a name, its UUID, where it is and what is in it.
fn element(kind: &str, name: &str, matrix: &str, inside: &str) -> String {
    let uuid = uuid(name);
    format!(r#"<{kind} uuid="{uuid}" name="{name}">{matrix}{inside}</{kind}>"#)
}

fn list(children: &[String]) -> String {
    format!("<ChildList>{}</ChildList>", children.concat())
}

fn drawing(geometry: &str) -> String {
    format!("<Geometries>{geometry}</Geometries>")
}

fn fixture(name: &str, x: f64, address: u32, children: &str) -> String {
    let inside = format!(
        r#"<GDTFSpec>Probe.gdtf</GDTFSpec><GDTFMode>Standard</GDTFMode>
<Addresses><Address break="0">{address}</Address></Addresses>{children}"#
    );
    element("Fixture", name, &at(x, 0.0, 3000.0), &inside)
}

/// The riser's own model.
fn riser() -> Vec<u8> {
    glb(&box_mesh(Vec3::new(2.0, 0.4, 1.0)), &Material::default())
}

/// A light in a mode that Luma cannot drive, of a file it can read.
fn undriven() -> String {
    fixture(
        "undriven",
        3000.0,
        700,
        &drawing(r#"<Geometry3D fileName="riser.glb"/>"#),
    )
    .replace("Probe.gdtf", "Other.gdtf")
}

/// Two patched lights, one with an object hung from it and one with a truss
/// mounted on its lens, a light on channels already taken and one with no
/// address, and one whose GDTF Luma cannot drive. A turned group with a riser, its mirrored and stretched twin, an
/// empty group and a prop whose model is not in the file. A second layer with
/// nothing in it.
pub(crate) fn rig() -> Vec<u8> {
    let hood = drawing(r#"<Geometry3D fileName="lamp.glb"/>"#)
        + &list(&[element(
            "Truss",
            "hood",
            &at(0.0, 0.0, -200.0),
            "<ChildPosition>Base.Beam</ChildPosition>",
        )]);
    let flag = list(&[element(
        "SceneObject",
        "flag",
        &at(0.0, 0.0, -500.0),
        &list(&[fixture("rider", 20.0, 540, "")]),
    )]);
    let model = |file: &str| drawing(&format!(r#"<Geometry3D fileName="{file}"/>"#));
    let set = list(&[
        element(
            "SceneObject",
            "riser",
            &at(500.0, 0.0, 400.0),
            &model("riser.glb"),
        ),
        element(
            "SceneObject",
            "twin",
            "<Matrix>{-1,0,0}{0,2,0}{0,0,1}{3000,0,400}</Matrix>",
            &drawing(&format!(r#"<Symbol symdef="{}"/>"#, uuid("block"))),
        ),
        element("GroupObject", "empty", &at(0.0, 100.0, 0.0), &list(&[])),
        element("FocusPoint", "target", &at(0.0, 500.0, 0.0), ""),
        element("Truss", "prop", &at(0.0, 200.0, 0.0), &model("gone.glb")),
    ]);
    let objects = [
        fixture("left", -1000.0, 1, &hood),
        fixture(
            "right",
            1000.0,
            513,
            &format!(
                "<FixtureID>A001</FixtureID><Focus>{}</Focus>{flag}",
                uuid("target")
            ),
        ),
        fixture("shared", 0.0, 3, ""),
        fixture("spare", 2000.0, 0, "<FixtureID>2</FixtureID>"),
        fixture("outside", 100., u32::MAX, ""),
        undriven(),
        element(
            "GroupObject",
            "set",
            "<Matrix>{0,1,0}{-1,0,0}{0,0,1}{0,2000,0}</Matrix>",
            &set,
        ),
    ];
    let layers = [
        element("Layer", "Rig", "", &list(&objects)),
        element("Layer", "Notes", &at(0.0, 0.0, 10.0), &list(&[])),
    ]
    .concat();
    packed(&layers)
}

/// The layers as an archive, with the files they name.
fn packed(layers: &str) -> Vec<u8> {
    let block = uuid("block");
    let xml = format!(
        r#"<GeneralSceneDescription verMajor="1" verMinor="6"><Scene>
<AUXData><Symdef uuid="{block}"><ChildList><Geometry3D fileName="riser.glb"/></ChildList></Symdef></AUXData>
<Layers>{layers}</Layers></Scene></GeneralSceneDescription>"#
    );
    let gdtf = imported::test_file("Probe", &[("Standard", 4)]);
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, data) in [
        ("GeneralSceneDescription.xml", xml.as_bytes()),
        ("Probe.gdtf", &gdtf),
        (
            "Other.gdtf",
            &imported::test_file("Other", &[("Standard", 0)]),
        ),
        ("riser.glb", &riser()),
        ("notes.vendor", b"a program's own"),
    ] {
        zip.start_file(name, SimpleFileOptions::default()).unwrap();
        zip.write_all(data).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

fn resources() -> std::path::PathBuf {
    crate::resources::source_resources_root().expect("the shipped bundle")
}

async fn library(directory: &Path) -> AppServices {
    crate::test_support::signed_in(directory, resources()).await
}

async fn imported(services: &AppServices, mvr: Vec<u8>) -> Imported {
    let files = services.venue_files();
    import(&services.db.0, files, TEST_OWNER, "Probe rig", mvr)
        .await
        .unwrap()
}

async fn exported(services: &AppServices, venue_id: &str) -> Vec<u8> {
    let files = services.venue_files();
    let export = mvr_export::export(&services.db.0, files, &resources(), venue_id, false).await;
    export.unwrap().mvr.bytes().to_vec()
}

async fn held(services: &AppServices, venue_id: &str) -> (VenueGraphRows, Vec<PatchedFixture>) {
    let resource = VenueResource::Venue(venue_id);
    let mut access = VenueAccess::<Read>::read(&services.db.0, resource)
        .await
        .unwrap();
    let rows = venue_graph_db::get_graph(&mut access).await.unwrap();
    let patch = fixtures_db::get_patched_fixtures(&mut access)
        .await
        .unwrap();
    (rows, patch)
}

fn named<'a>(rows: &'a VenueGraphRows, name: &str) -> &'a VenueNode {
    let found = rows.nodes.iter().find(|n| n.label.as_deref() == Some(name));
    found.unwrap_or_else(|| panic!("{name} is not in {:?}", rows.nodes))
}

/// What an MVR says of one object, whichever way the file puts it.
#[derive(Debug, Clone)]
pub(crate) struct Said {
    kind: String,
    uuid: String,
    parent: Option<String>,
    /// Where it stands in the file's world, metres.
    pub(crate) at: DAffine3,
    number: Option<String>,
    addresses: Vec<u32>,
    /// Its mode and its GDTF's bytes.
    fixture: Option<(String, Vec<u8>)>,
    /// The corners of what it draws, in the file's world, metres.
    corners: Vec<DVec3>,
}

impl Said {
    #[track_caller]
    fn same(&self, other: &Self) {
        assert_eq!(
            (&self.kind, &self.uuid, &self.parent, &self.addresses),
            (&other.kind, &other.uuid, &other.parent, &other.addresses)
        );
        assert!(self.fixture == other.fixture, "GDTF mode or file changed");
        self.stands(other);
        self.draws(other);
    }

    #[track_caller]
    fn stands(&self, other: &Self) {
        let (a, b) = (self.at, other.at);
        assert!(a.abs_diff_eq(b, 1e-9), "{a} is not {b}");
    }

    #[track_caller]
    pub(crate) fn draws(&self, other: &Self) {
        assert_eq!(self.corners.len(), other.corners.len());
        for (a, b) in self.corners.iter().zip(&other.corners) {
            assert!(a.distance(*b) < 1e-4, "{a} is not {b}");
        }
    }
}

/// Everything an MVR says, by the names of its objects.
pub(crate) fn said(mvr: &[u8]) -> BTreeMap<String, Said> {
    let mvr = Mvr::read(mvr.to_vec()).unwrap();
    let files = mvr.files(|name| name != luma_mvr::SCENE, 1 << 30).unwrap();
    let matrix = |m: &luma_mvr::Matrix| {
        let [u, v, w, o] = m.0.map(DVec3::from_array);
        DAffine3::from_cols(u, v, w, o / 1000.0)
    };
    let mut worlds: Vec<DAffine3> = Vec::new();
    let mut said = BTreeMap::new();
    for object in mvr.objects() {
        let parent = object.parent.map(|p| &mvr.objects()[p]);
        let world =
            object.parent.map_or(DAffine3::IDENTITY, |p| worlds[p]) * matrix(&object.matrix);
        worlds.push(world);
        let mut corners = Vec::new();
        for geometry in &object.geometry {
            let sources = match &geometry.source {
                luma_mvr::Source::File(_) => vec![geometry],
                luma_mvr::Source::Symbol(uuid) => {
                    let mut symdefs = mvr.symdefs().iter();
                    let symdef = symdefs.find(|symdef| symdef.uuid == *uuid).unwrap();
                    symdef.geometry.iter().collect()
                }
            };
            for source in sources {
                let luma_mvr::Source::File(name) = &source.source else {
                    panic!("a symbol in a symbol");
                };
                let Some(bytes) = files.get(name) else {
                    continue;
                };
                let glb = mesh_import::from_slice(bytes).unwrap().glb;
                let nodes = glb.world_matrices(glam::Mat4::IDENTITY, &Default::default());
                for (node, inside) in glb.nodes.iter().zip(nodes) {
                    for &p in &node.primitives {
                        corners.extend(glb.primitives[p].vertices.iter().map(|v| {
                            let v = inside.transform_point3(v.position.into()).as_dvec3();
                            let v = DVec3::new(v.x, -v.z, v.y);
                            (world * matrix(&geometry.matrix)).transform_point3(v)
                        }));
                    }
                }
            }
        }
        let about = Said {
            kind: object.kind.clone(),
            uuid: object.uuid.clone(),
            parent: parent.map(|p| p.name.clone()),
            at: world,
            number: object.fixture_id.clone(),
            addresses: object.addresses.iter().map(|a| a.absolute).collect(),
            fixture: object
                .gdtf_mode
                .clone()
                .zip(object.gdtf_spec.as_ref().map(|spec| files[spec].clone())),
            corners,
        };
        assert!(said.insert(object.name.clone(), about).is_none());
    }
    said
}

/// Where a node held by its transform is, from its parent.
fn local(node: &VenueNode) -> DMat4 {
    match &node.placement {
        Some(Edge {
            attachment: Attachment::Free { at: from, .. },
            ..
        }) => from.matrix(),
        _ => panic!("{node:?}"),
    }
}

async fn write<'a>(services: &'a AppServices, venue: &'a str) -> VenueAccess<'a, Writes> {
    VenueAccess::<Writes>::write(&services.db.0, VenueResource::Venue(venue))
        .await
        .unwrap()
}

#[tokio::test]
async fn an_import_makes_native_nodes_and_keeps_no_archive() {
    let directory = tempfile::tempdir().unwrap();
    let services = library(directory.path()).await;
    let made = imported(&services, rig()).await;
    let (rows, patch) = held(&services, &made.venue.id).await;

    let mut addresses: Vec<_> = patch
        .iter()
        .map(|row| {
            (
                row.label.as_deref().unwrap(),
                row.footprint().map(|at| (at.universe(), at.address())),
            )
        })
        .collect();
    addresses.sort();
    assert_eq!(
        addresses,
        [
            ("left", Some((1, 1))),
            ("outside", None),
            ("rider", Some((2, 28))),
            ("right", Some((2, 1))),
            ("shared", None),
            ("spare", None),
            ("undriven", None)
        ]
    );
    for row in &patch {
        let node = named(&rows, row.label.as_deref().unwrap());
        assert_eq!(node.kind, "fixture");
        assert_eq!(node.id, row.id);
        assert_eq!(row.address_pinned, row.footprint().is_some());
        if row.label.as_deref() == Some("undriven") {
            assert_eq!(row.num_channels, 0);
            assert!(imported::parse(&row.fixture_path).is_some());
        } else {
            assert_eq!(row.num_channels, 4);
            let definition =
                crate::fixtures::definition(directory.path(), &row.fixture_path).unwrap();
            assert_eq!(definition.model, "Probe");
        }
    }

    let parent = |name: &str| {
        let parent = &named(&rows, name).placement.as_ref().unwrap().parent;
        let parent = rows.nodes.iter().find(|n| n.id == *parent).unwrap();
        parent.label.clone().unwrap_or_else(|| parent.kind.clone())
    };
    for (name, want) in [
        ("Rig", "venue"),
        ("Notes", "venue"),
        ("set", "Rig"),
        ("empty", "set"),
        ("riser", "set"),
        ("flag", "right"),
        ("hood", "left"),
        ("rider", "flag"),
    ] {
        assert_eq!(parent(name), want, "{name}");
    }
    for (name, kind) in [
        ("Rig", "layer"),
        ("Notes", "layer"),
        ("set", "group"),
        ("empty", "group"),
        ("flag", "piece"),
        ("hood", "piece"),
        ("prop", "piece"),
    ] {
        let node = named(&rows, name);
        assert_eq!((node.kind.as_str(), &node.catalog_ref), (kind, &None));
    }
    // A model placed as it is keeps its bytes, and what Luma makes is a GLB.
    let own = format!("glb:{}", FileHash::of(&riser()));
    let drawn = |name: &str| named(&rows, name).catalog_ref.clone().unwrap();
    assert_eq!(drawn("riser"), own);
    let twin = drawn("twin");
    let bent = twin.strip_prefix(&own).unwrap();
    assert!(bent.starts_with('@'), "the same file, stretched: {bent}");
    assert_eq!(
        drawn("shared"),
        drawn("spare"),
        "the same housing, without a patch"
    );
    let files = services.venue_files().list(&made.venue.id).await.unwrap();
    let mut kept: Vec<_> = files
        .iter()
        .map(|f| (f.name.as_str(), f.media_type.as_str()))
        .collect();
    kept.sort_unstable();
    assert_eq!(
        kept,
        [
            ("Other.gdtf", imported::MEDIA_TYPE),
            ("Probe.gdtf", imported::MEDIA_TYPE),
            ("riser.glb", MODEL_MEDIA_TYPE),
        ]
    );

    let warned = |name: &str, warning: Warning| {
        let found = &made.left_out.objects;
        assert!(found.contains(&(name.into(), warning)), "{found:?}");
    };
    warned("shared", Warning::Overlap(3));
    warned("spare", Warning::Unpatched);
    assert!(
        !made.left_out.objects.iter().any(|(name, _)| name == "hood"),
        "the part it is on is there and does not move"
    );
    assert_eq!(made.left_out.ignored, ["notes.vendor"]);
    let lacks: Vec<_> = made.left_out.models.iter().map(|(_, what)| what).collect();
    assert_eq!(lacks, ["gone.glb"]);
}

/// A housing without a Beam still takes up space on the DMX line.
/// Keep the first address, reject the overlap and never invent a driver.
#[tokio::test]
async fn an_unsupported_light_can_reserve_its_address_and_keep_its_model() {
    use crate::mvr_import::tests::archive;

    let gdtf = archive(&[(
        "description.xml",
        br#"<GDTF DataVersion="1.2">
        <FixtureType Name="Prop"><Geometries><Geometry Name="Body"/></Geometries>
        <DMXModes><DMXMode Name="Standard" Geometry="Body"><DMXChannels>
        <DMXChannel Offset="1" Geometry="Body"/>
        <DMXChannel Offset="4,5" Geometry="Body"/>
        </DMXChannels></DMXMode></DMXModes></FixtureType></GDTF>"#,
    )]);
    let model = drawing(r#"<Geometry3D fileName="riser.glb"/>"#);
    let objects = list(&[
        fixture("prop", 0., 513, &model),
        fixture("overlap", 100., 517, ""),
        fixture("next", 200., 518, ""),
    ]);
    let layer = element("Layer", "Rig", "", &objects);
    let xml = format!(
        r#"<GeneralSceneDescription verMajor="1" verMinor="6"><Scene><Layers>{layer}</Layers></Scene></GeneralSceneDescription>"#
    );
    let file = archive(&[
        ("GeneralSceneDescription.xml", xml.as_bytes()),
        ("Probe.gdtf", &gdtf),
        ("riser.glb", &riser()),
    ]);
    let directory = tempfile::tempdir().unwrap();
    let services = library(directory.path()).await;
    let made = imported(&services, file.clone()).await;
    let (rows, patch) = held(&services, &made.venue.id).await;
    assert_eq!(patch.len(), 3);
    let row = patch
        .iter()
        .find(|r| r.label.as_deref() == Some("prop"))
        .unwrap();
    assert_eq!(row.num_channels, 5);
    assert!(row.address_pinned);
    assert_eq!(
        row.footprint().map(|at| (at.universe(), at.address())),
        Some((2, 1))
    );
    assert_eq!(
        named(&rows, "prop").catalog_ref,
        Some(format!("glb:{}", FileHash::of(&riser())))
    );
    assert!(made
        .left_out
        .objects
        .contains(&("overlap".into(), Warning::Overlap(517))));
    assert!(made
        .left_out
        .objects
        .iter()
        .any(|(name, w)| name == "prop" && matches!(w, Warning::Unresolved(_))));
    let out = said(&exported(&services, &made.venue.id).await);
    said(&file)["prop"].same(&out["prop"]);
    assert!(out["overlap"].addresses.is_empty());
    assert_eq!(out["next"].addresses, [518]);
}

/// A light's inverted axes are part of the light, driven or not, patched or
/// not, whatever is done to its place, its patch or the venue.
#[tokio::test]
async fn inverted_axes_go_through_files_undo_and_a_template() {
    use crate::mvr_import::tests::archive;
    use crate::services::venue_template;

    let both = "<DMXInvertPan>true</DMXInvertPan><DMXInvertTilt>true</DMXInvertTilt>";
    let objects = [
        fixture("pan", 0.0, 1, "<DMXInvertPan>true</DMXInvertPan>"),
        fixture("tilt", 100.0, 11, "<DMXInvertTilt>true</DMXInvertTilt>"),
        fixture("loose", 200.0, 0, both),
        fixture("lost", 300.0, 21, both).replace("Probe.gdtf", "Other.gdtf"),
        fixture("plain", 400.0, 31, ""),
        element("SceneObject", "deck", &at(0.0, 0.0, 0.0), both),
    ];
    let layer = element("Layer", "Rig", "", &list(&objects));
    let xml = format!(
        r#"<GeneralSceneDescription verMajor="1" verMinor="6"><Scene><Layers>{layer}</Layers></Scene></GeneralSceneDescription>"#
    );
    let file = archive(&[
        ("GeneralSceneDescription.xml", xml.as_bytes()),
        (
            "Probe.gdtf",
            &imported::test_file("Probe", &[("Standard", 4)]),
        ),
        (
            "Other.gdtf",
            &imported::test_file("Other", &[("Standard", 0)]),
        ),
    ]);
    let want = [
        ("lost", true, true),
        ("loose", true, true),
        ("pan", true, false),
        ("plain", false, false),
        ("tilt", false, true),
    ]
    .map(|(name, pan, tilt)| (name.to_owned(), pan, tilt));
    let inverted = |patch: &[PatchedFixture]| {
        let mut rows: Vec<_> = patch
            .iter()
            .map(|row| (row.label.clone().unwrap(), row.invert_pan, row.invert_tilt))
            .collect();
        rows.sort();
        rows
    };
    let mut want = want.to_vec();
    want.sort();

    let directory = tempfile::tempdir().unwrap();
    let services = library(directory.path()).await;
    let made = imported(&services, file).await;
    // Only a light has axes to invert.
    let about = |object: &str, what: &str| {
        let warning = (object.to_owned(), Warning::Ignored(what.into()));
        made.left_out.objects.contains(&warning)
    };
    assert!(about("deck", "DMXInvertPan") && about("deck", "DMXInvertTilt"));
    assert!(!about("pan", "DMXInvertPan"));
    let venue = made.venue;
    let before = held(&services, &venue.id).await;
    assert_eq!(inverted(&before.1), want);

    let resources = resources();
    let stage = Stage::new(&services.db.0, &resources, &venue.id);
    let ids: Vec<_> = before.1.iter().map(|row| row.id.clone()).collect();
    stage.delete_subtrees(&ids).await.unwrap();
    assert!(held(&services, &venue.id).await.1.is_empty());
    stage.restore(&before.0, &before.1).await.unwrap();
    let mut access = write(&services, &venue.id).await;
    let pan = named(&before.0, "pan").id.clone();
    patch_service::set_address(&mut access, &pan, 3, 7)
        .await
        .unwrap();
    access.commit().await.unwrap();
    assert_eq!(inverted(&held(&services, &venue.id).await.1), want);

    let file = exported(&services, &venue.id).await;
    let again = imported(&services, file.clone()).await.venue;
    assert_eq!(inverted(&held(&services, &again.id).await.1), want);
    let mvr = Mvr::read(file).unwrap();
    let deck = mvr.objects().iter().find(|o| o.name == "deck").unwrap();
    assert!(!deck.invert_pan && !deck.invert_tilt);

    let mut access = VenueAccess::<Read>::read(&services.db.0, VenueResource::Venue(&venue.id))
        .await
        .unwrap();
    let template = venue_template::of(&mut access).await.unwrap();
    drop(access);
    let copy = venue_template::create(&services.db.0, template)
        .await
        .unwrap();
    assert_eq!(inverted(&held(&services, &copy.id).await.1), want);
}

/// Traversal order records the order of layers and siblings. Compare parents
/// by index so even empty or identically named groups are distinguishable.
pub(crate) fn hierarchy(bytes: &[u8]) -> Vec<(String, Option<usize>)> {
    let mvr = Mvr::read(bytes.to_vec()).unwrap();
    mvr.objects()
        .iter()
        .map(|o| (o.uuid.clone(), o.parent))
        .collect()
}

#[tokio::test]
async fn a_loose_group_stays_a_group_and_a_layer_cannot_be_nested() {
    let directory = tempfile::tempdir().unwrap();
    let services = library(directory.path()).await;
    let venue = imported(&services, rig()).await.venue;
    let (rows, _) = held(&services, &venue.id).await;
    let layer = named(&rows, "Rig");
    let empty = named(&rows, "empty");
    assert_eq!(layer.kind, "layer");
    assert_eq!(empty.kind, "group");
    let resources = resources();
    let stage = Stage::new(&services.db.0, &resources, &venue.id);
    let parent = &named(&rows, "set").id;
    stage
        .rehang(&empty.id, Edge::free(parent, LocalTransform::IDENTITY))
        .await
        .unwrap();
    assert_eq!(
        hierarchy(&rig()),
        hierarchy(&exported(&services, &venue.id).await)
    );
    let root = &layer.placement.as_ref().unwrap().parent;
    stage
        .rehang(&empty.id, Edge::free(root, LocalTransform::IDENTITY))
        .await
        .unwrap();
    assert!(stage
        .rehang(&layer.id, Edge::free(&empty.id, LocalTransform::IDENTITY))
        .await
        .is_err());
    let file = exported(&services, &venue.id).await;
    let out = said(&file);
    assert_eq!(out["empty"].kind, "GroupObject");
    assert_eq!(out["empty"].uuid, uuid("empty"));
    assert_eq!(out["Rig"].kind, "Layer");
    assert_eq!(out["Notes"].kind, "Layer");
}

#[tokio::test]
async fn an_imported_venue_reopens_and_goes_out_as_what_came_in() {
    let directory = tempfile::tempdir().unwrap();
    let services = library(directory.path()).await;
    let venue = imported(&services, rig()).await.venue;
    drop(services);

    let services = library(directory.path()).await;
    let first = exported(&services, &venue.id).await;
    assert_eq!(hierarchy(&rig()), hierarchy(&first));
    let (came, went) = (said(&rig()), said(&first));
    assert_eq!(
        came.keys().collect::<Vec<_>>(),
        went.keys().collect::<Vec<_>>()
    );
    for name in ["Rig", "Notes", "left", "right", "set", "riser", "empty"] {
        came[name].same(&went[name]);
    }
    // Its stretch is its geometry's now, and it is drawn where it was.
    assert_eq!(came["twin"].uuid, went["twin"].uuid);
    came["twin"].draws(&went["twin"]);
    // The file that three of them draw goes out once, as a symbol.
    let written = Mvr::read(first.clone()).unwrap();
    let [symdef] = written.symdefs() else {
        panic!("{:?}", written.symdefs());
    };
    assert_eq!(symdef.name, "riser");
    assert!(written.file("riser.glb").unwrap() == riser());
    let objects = written.objects().iter();
    let places = |o: &&luma_mvr::Object| {
        let symbol = luma_mvr::Source::Symbol(symdef.uuid.clone());
        o.geometry.iter().any(|g| g.source == symbol)
    };
    let placing: Vec<_> = objects.filter(places).map(|o| o.name.as_str()).collect();
    assert_eq!(placing, ["undriven", "riser", "twin"]);
    for name in ["shared", "spare", "undriven", "outside"] {
        assert_eq!(went[name].kind, "Fixture");
        assert!(came[name].fixture == went[name].fixture, "{name}");
        assert!(went[name].addresses.is_empty());
    }
    came["rider"].same(&went["rider"]);
    came["undriven"].draws(&went["undriven"]);
    // Shapeless scenery is a group in the native graph.
    for (name, kind) in [("flag", "GroupObject"), ("hood", "Truss")] {
        assert_eq!(went[name].kind, kind);
        assert_eq!(came[name].parent, went[name].parent);
        came[name].stands(&went[name]);
        came[name].draws(&went[name]);
    }
    assert_eq!(mounting(&rig())["hood"], mounting(&first)["hood"]);
    // A truss is one though its model is lost.
    assert_eq!(went["prop"].kind, "Truss");
    came["prop"].stands(&went["prop"]);
    for name in ["shared", "spare", "undriven", "flag", "hood", "prop"] {
        let (came, went) = (&came[name], &went[name]);
        assert_eq!(came.uuid, went.uuid, "{name}");
        assert!(
            came.at.translation.distance(went.at.translation) < 1e-9,
            "{name}"
        );
    }
    // Every file in it is one that its objects name.
    let mvr = Mvr::read(first.clone()).unwrap();
    assert!(!mvr
        .file_names()
        .unwrap()
        .iter()
        .any(|n| n == "notes.vendor"));

    // And from here on a trip through a file changes nothing.
    let mut last = went;
    let mut file = first;
    for _ in 0..3 {
        let made = imported(&services, file).await;
        let quiet = |w: &Warning| matches!(w, Warning::Unpatched | Warning::Unresolved(_));
        let found = &made.left_out;
        assert!(found.objects.iter().all(|(_, w)| quiet(w)), "{found:?}");
        assert!(
            found.models.is_empty() && found.ignored.is_empty(),
            "{found:?}"
        );
        file = exported(&services, &made.venue.id).await;
        assert_eq!(hierarchy(&rig()), hierarchy(&file));
        let next = said(&file);
        assert_eq!(last.len(), next.len());
        for (name, last) in &last {
            assert_eq!(last.number, next[name].number);
            last.same(&next[name]);
        }
        last = next;
    }
}

/// The box the model of the node called `name` takes up, in its node's axes.
async fn boxed(services: &AppServices, venue_id: &str, name: &str) -> luma_scene::Aabb {
    let files = services.venue_files();
    let geometry = VenueGeometry::load(&services.db.0, files, &resources(), venue_id)
        .await
        .unwrap();
    let (rows, _) = held(services, venue_id).await;
    let id = &named(&rows, name).id;
    let (scene, _) = geometry.scene();
    let piece = scene.pieces.iter().find(|piece| &piece.id == id).unwrap();
    match &piece.geometry {
        Geometry::Model(model) => model.bounds().unwrap(),
        _ => panic!("{name} draws no model of the venue's own"),
    }
}

/// The twin draws the riser's file, mirrored and stretched.
#[tokio::test]
async fn one_model_is_resized_in_proportion_on_its_foot_and_undone() {
    let directory = tempfile::tempdir().unwrap();
    let services = library(directory.path()).await;
    let venue = imported(&services, rig()).await.venue.id;
    let (before, patch) = held(&services, &venue).await;
    let twin = named(&before, "twin");
    let old = twin.catalog_ref.as_deref().unwrap();
    let was = boxed(&services, &venue, "twin").await;
    let riser = boxed(&services, &venue, "riser").await;

    let resources = resources();
    let stage = Stage::new(&services.db.0, &resources, &venue);
    let files = services.venue_files();
    for dimension in Dimension::ALL {
        let (held_now, _) = held(&services, &venue).await;
        let current = named(&held_now, "twin").catalog_ref.clone().unwrap();
        stage
            .resize_model(files, Some(10), &twin.id, &current, dimension, 3.0)
            .await
            .unwrap();
        let now = boxed(&services, &venue, "twin").await;
        assert!((dimension.of(&now).unwrap() - 3.0).abs() < 1e-4);
        let factor = now.size() / was.size();
        assert!(factor.abs_diff_eq(Vec3::splat(factor.x), 1e-4), "{factor}");
        let foot = |b: &luma_scene::Aabb| b.center().with_y(b.min.y);
        assert!(foot(&now).abs_diff_eq(foot(&was), 1e-4));
    }
    assert_eq!(boxed(&services, &venue, "riser").await.size(), riser.size());

    // Nothing but the model of that one node.
    let (mut after, _) = held(&services, &venue).await;
    let node = after.nodes.iter_mut().find(|n| n.id == twin.id).unwrap();
    assert_ne!(node.catalog_ref.as_deref(), Some(old));
    node.catalog_ref = Some(old.into());
    assert_eq!(json!(after), json!(before));

    stage.restore(&before, &patch).await.unwrap();
    assert_eq!(json!(held(&services, &venue).await.0), json!(before));
}

#[tokio::test]
async fn a_resize_is_refused_early_stale_or_for_anything_but_a_piece() {
    let directory = tempfile::tempdir().unwrap();
    let services = library(directory.path()).await;
    let venue = imported(&services, rig()).await.venue.id;
    let (before, _) = held(&services, &venue).await;
    let resources = resources();
    let stage = Stage::new(&services.db.0, &resources, &venue);
    let files = services.venue_files();
    let drawn = |name: &str| named(&before, name).catalog_ref.clone().unwrap();
    let id = |name: &str| named(&before, name).id.clone();
    let resize = |format, name: &str, was: String, metres| {
        let (stage, id) = (&stage, id(name));
        async move {
            let wide = Dimension::Width;
            let made = stage.resize_model(files, format, &id, &was, wide, metres);
            made.await.map(|_| ())
        }
    };

    // No server has said it holds one, or it said it does not.
    for format in [None, Some(7), Some(9)] {
        let early = resize(format, "riser", drawn("riser"), 3.0).await;
        assert!(matches!(early, Err(StageError::Refused(_))), "{format:?}");
    }
    let command = json!({
        "venueId": venue, "nodeId": id("riser"), "was": drawn("riser"),
        "dimension": "width", "metres": 3.0,
    });
    let command = crate::dispatch::dispatch(&services, "resize_model", &command).await;
    assert!(matches!(command, Err(CommandError::Invalid(_))));

    // The twin's size was read, not the riser's.
    let stale = resize(Some(10), "riser", drawn("twin"), 3.0).await;
    assert!(matches!(stale, Err(StageError::Refused(_))), "{stale:?}");
    // A light that draws a model, a group, and a catalog piece's ref.
    for (name, was) in [
        ("undriven", drawn("undriven")),
        ("set", drawn("riser")),
        ("riser", "truss/straight".to_owned()),
    ] {
        let other = resize(Some(10), name, was, 3.0).await;
        assert!(matches!(other, Err(StageError::Refused(_))), "{name}");
    }
    for metres in [0.0, -1.0, 501.0, f64::NAN, f64::INFINITY] {
        let size = resize(Some(10), "riser", drawn("riser"), metres).await;
        assert!(matches!(size, Err(StageError::Refused(_))), "{metres}");
    }
    assert_eq!(json!(held(&services, &venue).await.0), json!(before));

    // The same call goes through once nothing is in its way.
    resize(Some(10), "riser", drawn("riser"), 3.0)
        .await
        .unwrap();
}

#[tokio::test]
async fn every_edit_is_in_the_next_file_and_comes_back_from_it() {
    let directory = tempfile::tempdir().unwrap();
    let services = library(directory.path()).await;
    let venue = imported(&services, rig()).await.venue;
    let before = said(&exported(&services, &venue.id).await);
    let (rows, patch) = held(&services, &venue.id).await;
    let id = |name: &str| named(&rows, name).id.clone();
    let resources = resources();
    let stage = Stage::new(&services.db.0, &resources, &venue.id);

    // Add a model of the person's own, and a light in the group.
    let crate_ = glb(&box_mesh(Vec3::splat(0.5)), &Material::default());
    let turn = DQuat::from_rotation_y(0.4);
    let stood = LocalTransform::new(DVec3::new(4.0, 0.25, -1.0), turn).unwrap();
    stage
        .place_model(services.venue_files(), "crate.glb", crate_.clone(), stood)
        .await
        .unwrap();
    let mut access = write(&services, &venue.id).await;
    let hung = LocalTransform::new(DVec3::new(0.0, 2.0, 0.0), DQuat::IDENTITY).unwrap();
    let left = patch
        .iter()
        .find(|p| p.label.as_deref() == Some("left"))
        .unwrap();
    crate::services::fixture_create::create(
        &mut access,
        &mut Default::default(),
        crate::services::fixture_create::NewFixture {
            manufacturer: &left.manufacturer,
            model: &left.model,
            mode_name: &left.mode_name,
            fixture_path: &left.fixture_path,
            catalog_ref: Some(&left.fixture_path),
            channels: 4,
            footprint: Footprint::new(3, 100, 4),
            pinned: true,
            name: crate::services::fixture_create::Naming::Given("added".into()),
            placement: Edge::free(id("set"), hung),
        },
    )
    .await
    .unwrap();
    // Rename, repatch and remove.
    venue_graph_db::set_label(&mut access, &id("riser"), Some("drum riser"))
        .await
        .unwrap();
    patch_service::set_address(&mut access, &id("right"), 4, 33)
        .await
        .unwrap();
    venue_graph::commit_graph(access).await.unwrap();
    stage
        .delete_subtrees(&[id("left"), id("empty"), id("Notes")])
        .await
        .unwrap();
    // Move a group with what is in it, and take one thing out of it.
    let up = DMat4::from_translation(DVec3::Y) * local(named(&rows, "set"));
    stage
        .move_free(&[(id("set"), LocalTransform::from_matrix(up).unwrap())])
        .await
        .unwrap();
    let twin = local(named(&rows, "twin"));
    let out = Edge::free(id("Rig"), LocalTransform::from_matrix(up * twin).unwrap());
    stage.rehang(&id("twin"), out).await.unwrap();

    let file = exported(&services, &venue.id).await;
    let after = said(&file);
    assert_eq!(after["right"].number.as_deref(), Some("A001"), "repatched");
    assert_eq!(after["spare"].number.as_deref(), Some("2"), "unpatched");
    let mut numbers = HashSet::new();
    for light in after.values().filter(|o| o.kind == "Fixture") {
        let number = light.number.as_deref().unwrap();
        assert!(
            numbers.insert(luma_mvr::Fixture::numeric_id(number)),
            "{number}"
        );
    }
    for gone in ["left", "hood", "empty", "Notes", "riser"] {
        assert!(!after.contains_key(gone), "{gone}");
    }
    let raised = |name: &str| Said {
        // The room's up is the file's Z.
        at: DAffine3::from_translation(DVec3::Z) * before[name].at,
        corners: before[name].corners.iter().map(|c| *c + DVec3::Z).collect(),
        ..before[name].clone()
    };
    raised("set").same(&after["set"]);
    raised("riser").same(&after["drum riser"]);
    let twin = Said {
        parent: Some("Rig".into()),
        ..raised("twin")
    };
    twin.same(&after["twin"]);
    let right = Said {
        addresses: vec![3 * 512 + 33],
        ..before["right"].clone()
    };
    right.same(&after["right"]);
    before["spare"].same(&after["spare"]);
    let added = &after["added"];
    assert_eq!(added.parent.as_deref(), Some("set"));
    assert_eq!(added.addresses, [2 * 512 + 100]);
    assert!(added.fixture == before["right"].fixture);
    // What stands in the room itself has a layer of the venue's.
    let own = &after["crate.glb"];
    assert_eq!(own.parent.as_deref(), Some("Probe rig"));
    assert!(own.at.translation.distance(DVec3::new(-4.0, -1.0, 0.25)) < 1e-9);
    assert!(Mvr::read(file.clone()).unwrap().file("crate.glb").unwrap() == crate_);

    let again = imported(&services, file).await.venue;
    let back = said(&exported(&services, &again.id).await);
    assert_eq!(after.len(), back.len());
    for (name, after) in &after {
        after.same(&back[name]);
    }
    let (_, patch) = held(&services, &again.id).await;
    let mut patched: Vec<_> = patch
        .iter()
        .filter_map(|p| {
            let at = p.footprint()?;
            Some((p.label.clone().unwrap(), at.universe(), at.address()))
        })
        .collect();
    patched.sort();
    assert_eq!(
        patched,
        [
            ("added".into(), 3, 100),
            ("rider".into(), 2, 28),
            ("right".into(), 4, 33)
        ]
    );
}

#[tokio::test]
async fn one_file_imported_twice_is_two_venues_of_the_same_objects() {
    let directory = tempfile::tempdir().unwrap();
    let services = library(directory.path()).await;
    let one = imported(&services, rig()).await.venue;
    let two = imported(&services, rig()).await.venue;
    let ids = |rows: &VenueGraphRows| BTreeSet::from_iter(rows.nodes.iter().map(|n| n.id.clone()));
    let (a, b) = (
        held(&services, &one.id).await,
        held(&services, &two.id).await,
    );
    assert!(ids(&a.0).is_disjoint(&ids(&b.0)));
    let (a, b) = (
        exported(&services, &one.id).await,
        exported(&services, &two.id).await,
    );
    for (name, one) in said(&a) {
        one.same(&said(&b)[&name]);
    }
}

#[test]
fn an_id_crosses_there_and_back_and_stays_the_kind_it_was() {
    let venue = "6d1f0f2c-5a0e-4d0b-9a53-0c6f5f2b1a77";
    for id in [uuid("a"), "B8418183-C17D-806B-AA33-4126DD742AC1".into()] {
        let there = across(venue, &id);
        assert_ne!(there, id.to_lowercase());
        assert_eq!(across(venue, &there), id.to_lowercase());
        let version = |id: &str| Uuid::try_parse(id).unwrap().get_version_num();
        assert_eq!(version(&there), version(&id));
    }
    // Not a UUID, so the first crossing makes one of it.
    for id in ["layer/1", "", "00000000-0000-0000-0000-000000000000"] {
        let there = across(venue, id);
        assert_eq!(there, across(venue, id));
        assert_eq!(across(venue, &across(venue, &there)), there);
    }
}

#[tokio::test]
async fn a_different_account_cannot_inherit_an_import_in_progress() {
    let directory = tempfile::tempdir().unwrap();
    let services = library(directory.path()).await;
    let pool = &services.db.0;
    let made = import(pool, services.venue_files(), "previous-owner", "Rig", rig()).await;
    assert!(matches!(made, Err(CommandError::Unauthorized(_))));
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM venues")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
async fn an_import_that_fails_part_way_leaves_no_venue() {
    let directory = tempfile::tempdir().unwrap();
    let services = library(directory.path()).await;
    // The last rows an import writes.
    sqlx::query(
        "CREATE TRIGGER refuse BEFORE INSERT ON venue_nodes WHEN NEW.kind = 'piece'
         BEGIN SELECT RAISE(ABORT, 'refused'); END",
    )
    .execute(&services.db.0)
    .await
    .unwrap();

    let made = import(
        &services.db.0,
        services.venue_files(),
        TEST_OWNER,
        "Probe rig",
        rig(),
    )
    .await;

    assert!(made.is_err());
    let left: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM venues) + (SELECT count(*) FROM venue_files)
              + (SELECT count(*) FROM fixtures)",
    )
    .fetch_one(&services.db.0)
    .await
    .unwrap();
    assert_eq!(left, 0);
}

/// The lights that are not patched are the lights of the venue in every other
/// way: they can be grouped, deleted, brought back and written out, and
/// through all of it they have no address.
#[tokio::test]
async fn a_light_that_is_not_patched_stays_one_through_undo_and_a_template() {
    use crate::database::local::groups as groups_db;
    use crate::services::{patch as patch_service, venue_template};

    let directory = tempfile::tempdir().unwrap();
    let services = library(directory.path()).await;
    let venue = imported(&services, rig()).await.venue;
    let resources = crate::resources::source_resources_root().unwrap();
    let stage = Stage::new(&services.db.0, &resources, &venue.id);
    let (rows, _) = held(&services, &venue.id).await;
    let ids = ["spare", "shared", "undriven"].map(|name| named(&rows, name).id.clone());

    let mut access = VenueAccess::<crate::database::local::venue_access::Write>::write(
        &services.db.0,
        VenueResource::Venue(&venue.id),
    )
    .await
    .unwrap();
    let group = groups_db::create_group(&mut access, Some("spares"), None, None, None)
        .await
        .unwrap();
    for id in &ids {
        groups_db::add_member_to_group(&mut access, id, &group.id, groups_db::WHOLE_FIXTURE)
            .await
            .unwrap();
    }
    access.commit().await.unwrap();

    let sorted = |(mut rows, mut patch): (VenueGraphRows, Vec<PatchedFixture>)| {
        rows.nodes.sort_by(|a, b| a.id.cmp(&b.id));
        patch.sort_by(|a, b| a.id.cmp(&b.id));
        let mut members: Vec<_> = rows
            .memberships
            .iter()
            .map(|m| m.fixture_id.clone())
            .collect();
        members.sort();
        (rows.nodes, format!("{patch:?}"), members)
    };
    let before = held(&services, &venue.id).await;
    assert_eq!(before.0.memberships.len(), 3);
    stage.delete_subtrees(&ids).await.unwrap();
    assert_eq!(held(&services, &venue.id).await.1.len(), 4);
    stage.restore(&before.0, &before.1).await.unwrap();
    assert_eq!(sorted(held(&services, &venue.id).await), sorted(before));

    // A whole venue made again from what this one holds.
    let mut access = VenueAccess::<Read>::read(&services.db.0, VenueResource::Venue(&venue.id))
        .await
        .unwrap();
    let template = venue_template::of(&mut access).await.unwrap();
    let taken = patch_service::universes_in_use(&mut access).await.unwrap();
    drop(access);
    assert_eq!(taken, [1, 2]);
    let text = serde_json::to_string(&template).unwrap();
    let template: crate::models::venue_graph::VenueTemplate = serde_json::from_str(&text).unwrap();
    let again = venue_template::create(&services.db.0, template)
        .await
        .unwrap();
    let copies = held(&services, &again.id).await.1;
    let unpatched = copies
        .iter()
        .filter(|row| row.footprint().is_none())
        .count();
    assert_eq!((copies.len(), unpatched), (7, 4));
}

/// Trusses, a screen and focus points, drawn and not, with lights aimed at a
/// point that comes after them, at a truss and at nothing.
fn roles() -> Vec<u8> {
    let model = drawing(r#"<Geometry3D fileName="riser.glb"/>"#);
    let aimed = |name: &str, x: f64, address: u32, at: String| {
        fixture(name, x, address, &format!("<Focus>{at}</Focus>"))
    };
    let turned = "<Matrix>{0,1,0}{-1,0,0}{0,0,1}{0,2000,500}</Matrix>";
    let objects = [
        element(
            "Truss",
            "bare",
            turned,
            &list(&[aimed("key", 100.0, 1, uuid("centre").to_uppercase())]),
        ),
        element("Truss", "box", &at(0.0, 0.0, 4000.0), &model),
        element(
            "VideoScreen",
            "wall",
            turned,
            &format!(
                r#"{model}<Sources><Source linkedGeometry="a" type="NDI">x</Source></Sources>"#
            ),
        ),
        element("VideoScreen", "feed", &at(5.0, 0.0, 0.0), ""),
        element("FocusPoint", "centre", &at(0.0, -3000.0, 1500.0), ""),
        element("FocusPoint", "cross", &at(1000.0, 0.0, 0.0), &model),
        aimed("fill", 200.0, 20, uuid("cross")),
        aimed("at truss", 300.0, 40, uuid("box")),
        aimed("at nothing", 400.0, 60, uuid("gone")),
    ];
    packed(&element("Layer", "Rig", "", &list(&objects)))
}

/// Each role, and the name of the point each light is aimed at.
fn purposes(rows: &VenueGraphRows) -> Vec<(String, Option<NodeRole>, Option<String>)> {
    let label = |id: &String| {
        let point = rows.nodes.iter().find(|node| node.id == *id);
        point
            .expect("a focus is in the venue")
            .label
            .clone()
            .unwrap()
    };
    let mut all: Vec<_> = rows
        .nodes
        .iter()
        .filter(|node| node.role.is_some() || node.focus.is_some())
        .map(|node| {
            let focus = node.focus.as_ref().map(label);
            (node.label.clone().unwrap(), node.role, focus)
        })
        .collect();
    all.sort_by(|a, b| a.0.cmp(&b.0));
    all
}

/// Each object's kind and what it is aimed at, as a file says it.
fn kinds(mvr: &[u8]) -> BTreeMap<String, (String, Option<String>)> {
    let mvr = Mvr::read(mvr.to_vec()).unwrap();
    let kinds = mvr.objects().iter().map(|object| {
        let focus = object.focus.as_ref().map(|uuid| uuid.to_lowercase());
        (object.name.clone(), (object.kind.clone(), focus))
    });
    kinds.collect()
}

#[tokio::test]
async fn roles_and_focus_points_come_in_and_go_out_drawn_or_not() {
    let directory = tempfile::tempdir().unwrap();
    let services = library(directory.path()).await;
    let made = imported(&services, roles()).await;
    let (rows, _) = held(&services, &made.venue.id).await;
    let role = |name: &str, role| (name.to_owned(), Some(role), None);
    let aim = |name: &str, at: &str| (name.to_owned(), None, Some(at.to_owned()));
    assert_eq!(
        purposes(&rows),
        [
            role("bare", NodeRole::Truss),
            role("box", NodeRole::Truss),
            role("centre", NodeRole::FocusPoint),
            role("cross", NodeRole::FocusPoint),
            role("feed", NodeRole::VideoScreen),
            aim("fill", "cross"),
            aim("key", "centre"),
            role("wall", NodeRole::VideoScreen),
        ]
    );
    // What it is for says nothing of what is drawn.
    for (name, drawn) in [
        ("bare", false),
        ("box", true),
        ("centre", false),
        ("cross", true),
    ] {
        assert_eq!(named(&rows, name).catalog_ref.is_some(), drawn, "{name}");
    }
    // What was not kept is said.
    let warned = |name: &str, warning| made.left_out.objects.contains(&(name.into(), warning));
    assert!(warned("at truss", Warning::NoFocus(uuid("box"))));
    assert!(warned("at nothing", Warning::NoFocus(uuid("gone"))));
    assert!(warned("wall", Warning::Ignored("Sources".into())));

    let mut want = kinds(&roles());
    want.get_mut("at truss").unwrap().1 = None;
    want.get_mut("at nothing").unwrap().1 = None;
    let came = said(&roles());
    let mut file = exported(&services, &made.venue.id).await;
    for _ in 0..2 {
        assert_eq!(kinds(&file), want);
        let went = said(&file);
        assert_eq!(came.len(), went.len());
        for (name, came) in &came {
            came.same(&went[name]);
        }
        let again = imported(&services, file).await.venue;
        file = exported(&services, &again.id).await;
    }
}

/// A light outlives the point it is aimed at, and undo gives it back.
#[tokio::test]
async fn a_focus_follows_edits_undo_and_a_template_and_never_dangles() {
    use crate::services::venue_template;

    let directory = tempfile::tempdir().unwrap();
    let services = library(directory.path()).await;
    let venue = imported(&services, roles()).await.venue;
    let resources = resources();
    let stage = Stage::new(&services.db.0, &resources, &venue.id);
    let before = held(&services, &venue.id).await;
    let id = |name: &str| named(&before.0, name).id.clone();

    // Moved and renamed, it is the same point.
    let moved = LocalTransform::new(DVec3::new(1.0, 2.0, 3.0), DQuat::IDENTITY).unwrap();
    stage.move_free(&[(id("centre"), moved)]).await.unwrap();
    let mut access = write(&services, &venue.id).await;
    venue_graph_db::set_label(&mut access, &id("centre"), Some("middle"))
        .await
        .unwrap();
    venue_graph::commit_graph(access).await.unwrap();
    let edited = held(&services, &venue.id).await.0;
    assert_eq!(named(&edited, "key").focus, Some(id("centre")));
    assert_eq!(named(&edited, "middle").role, Some(NodeRole::FocusPoint));

    stage.delete_subtrees(&[id("centre")]).await.unwrap();
    let after = held(&services, &venue.id).await.0;
    assert_eq!(named(&after, "key").focus, None);
    assert_eq!(named(&after, "fill").focus, Some(id("cross")));
    assert_eq!(kinds(&exported(&services, &venue.id).await)["key"].1, None);

    // Undo is the rows as the app keeps them.
    let kept = serde_json::to_string(&before.0).unwrap();
    let kept: VenueGraphRows = serde_json::from_str(&kept).unwrap();
    stage.restore(&kept, &before.1).await.unwrap();
    let back = held(&services, &venue.id).await.0;
    assert_eq!(back.nodes, before.0.nodes);

    // Rows aimed past themselves are refused whole.
    for astray in [id("box"), "gone".to_owned()] {
        let mut rows = before.0.clone();
        let key = rows.nodes.iter_mut().find(|node| node.id == id("key"));
        key.unwrap().focus = Some(astray);
        assert!(stage.restore(&rows, &before.1).await.is_err());
    }
    let mut rows = before.0.clone();
    let centre = rows.nodes.iter_mut().find(|node| node.id == id("centre"));
    centre.unwrap().role = None;
    assert!(stage.restore(&rows, &before.1).await.is_err());
    assert_eq!(held(&services, &venue.id).await.0.nodes, before.0.nodes);

    // A venue made from this one is aimed at its own points, and not at these.
    let mut access = VenueAccess::<Read>::read(&services.db.0, VenueResource::Venue(&venue.id))
        .await
        .unwrap();
    let template = venue_template::of(&mut access).await.unwrap();
    drop(access);
    let other = venue_template::create(&services.db.0, template)
        .await
        .unwrap();
    let copied = held(&services, &other.id).await.0;
    assert_eq!(purposes(&copied), purposes(&before.0));
    let mut access = write(&services, &venue.id).await;
    let foreign = named(&copied, "centre").id.clone();
    let refused = venue_graph_db::set_focus(&mut access, &id("key"), Some(&foreign)).await;
    assert!(refused.is_err(), "a point of another venue");
}

/// The server takes one write after another and refuses a light aimed at what
/// is not a focus point yet. So every write holds that, and not just the last.
#[tokio::test]
async fn every_write_of_a_focus_is_to_a_point_that_stands() {
    let directory = tempfile::tempdir().unwrap();
    let services = library(directory.path()).await;
    sqlx::raw_sql(
        "CREATE TRIGGER aimed_when_made BEFORE INSERT ON venue_nodes
         WHEN NEW.focus_id IS NOT NULL
         BEGIN SELECT RAISE(ABORT, 'aimed before its point'); END;
         CREATE TRIGGER aimed BEFORE UPDATE ON venue_nodes
         WHEN NEW.focus_id IS NOT NULL AND NOT EXISTS (
             SELECT 1 FROM venue_nodes WHERE id = NEW.focus_id AND role = 'focus_point')
         BEGIN SELECT RAISE(ABORT, 'aimed before its point'); END;
         CREATE TRIGGER released BEFORE DELETE ON venue_nodes
         WHEN EXISTS (SELECT 1 FROM venue_nodes WHERE focus_id = OLD.id)
         BEGIN SELECT RAISE(ABORT, 'still aimed at'); END;",
    )
    .execute(&services.db.0)
    .await
    .unwrap();
    let venue = imported(&services, roles()).await.venue;
    let resources = resources();
    let stage = Stage::new(&services.db.0, &resources, &venue.id);
    let before = held(&services, &venue.id).await;
    let id = |name: &str| named(&before.0, name).id.clone();
    // A light goes with its point, and one stays.
    stage
        .delete_subtrees(&[id("centre"), id("cross"), id("fill")])
        .await
        .unwrap();
    stage.restore(&before.0, &before.1).await.unwrap();
    assert_eq!(held(&services, &venue.id).await.0.nodes, before.0.nodes);
}

/// A copy is for what its source is for, and is aimed within the copy where
/// the point was copied with it.
#[tokio::test]
async fn a_copy_keeps_its_roles_and_is_aimed_at_the_copied_point() {
    let directory = tempfile::tempdir().unwrap();
    let services = library(directory.path()).await;
    let venue = imported(&services, roles()).await.venue;
    let resources = resources();
    let stage = Stage::new(&services.db.0, &resources, &venue.id);
    let (rows, _) = held(&services, &venue.id).await;
    let id = |name: &str| named(&rows, name).id.clone();
    let root = rows.nodes.iter().find(|node| node.kind == "venue");
    let root = root.unwrap().id.clone();

    // Only what stands on a socket is copied, so it all goes on a deck.
    let [first, deck] = [(); 2].map(|()| Uuid::new_v4().to_string());
    let mut access = write(&services, &venue.id).await;
    for (id, label, edge) in [
        (&first, "first", Edge::mated(&root, "bottom", "floor", 0.0)),
        (
            &deck,
            "deck",
            Edge::mated(&first, "edge_left", "edge_right", 0.0),
        ),
    ] {
        let catalog_ref = Some("stage_lab/stage_praticavel_2x1x1.glb");
        let label = Some(label);
        venue_graph_db::insert_node_with_id(
            &mut access,
            id,
            "stage",
            catalog_ref,
            label,
            Some(&edge),
        )
        .await
        .unwrap();
    }
    venue_graph::commit_graph(access).await.unwrap();
    for name in ["centre", "key", "fill"] {
        let edge = Edge::free(&deck, LocalTransform::IDENTITY);
        stage.rehang(&id(name), edge).await.unwrap();
    }
    stage
        .duplicate(&deck, &deck, "edge_right", false)
        .await
        .unwrap();

    let (rows, _) = held(&services, &venue.id).await;
    let copies: Vec<_> = rows
        .nodes
        .iter()
        .filter(|node| {
            let parent = node.placement.as_ref().map(|edge| &edge.parent);
            let parent = rows.nodes.iter().find(|n| Some(&n.id) == parent);
            parent.is_some_and(|n| n.label.as_deref() == Some("deck") && n.id != deck)
        })
        .collect();
    assert_eq!(copies.len(), 3);
    let point = copies.iter().find(|node| node.role.is_some()).unwrap();
    assert_eq!(point.role, Some(NodeRole::FocusPoint));
    let mut aims: Vec<_> = copies.iter().filter_map(|n| n.focus.clone()).collect();
    aims.sort();
    let mut want = [point.id.clone(), id("cross")];
    want.sort();
    assert_eq!(aims, want);
}

fn multipatch() -> Vec<u8> {
    let of = |parent: &str, light: String| {
        let link = format!(r#"<Fixture multipatch="{}" "#, uuid(parent));
        light.replace("<Fixture ", &link)
    };
    let lights = list(&[
        of("parent", fixture("apart", 2000., 101, "")),
        of("parent", fixture("dark", 3000., 0, "")),
        fixture("parent", 0., 1, "<FixtureID>A007</FixtureID>"),
    ]);
    let layer = element("Layer", "Rig", "", &lights);
    packed(&layer)
}

#[tokio::test]
async fn console_identity_follows_the_parent_but_addresses_are_independent() {
    use crate::services::venue_template;
    let directory = tempfile::tempdir().unwrap();
    let services = library(directory.path()).await;
    let venue = imported(&services, multipatch()).await.venue;
    let (rows, patch) = held(&services, &venue.id).await;
    let check = |patch: &[PatchedFixture]| {
        let light = |name: &str| {
            patch
                .iter()
                .find(|row| row.label.as_deref() == Some(name))
                .unwrap()
        };
        let parent = light("parent");
        assert_eq!(parent.footprint().map(|at| at.address()), Some(1));
        assert_eq!(parent.fixture_number.as_deref(), Some("A007"));
        for (name, address) in [("apart", Some(101)), ("dark", None)] {
            assert_eq!(light(name).multipatch_of.as_ref(), Some(&parent.id));
            assert_eq!(light(name).footprint().map(|at| at.address()), address);
        }
    };
    check(&patch);
    let resources = resources();
    let stage = Stage::new(&services.db.0, &resources, &venue.id);
    stage
        .delete_subtrees(&[named(&rows, "parent").id.clone()])
        .await
        .unwrap();
    let files = services.venue_files();
    let strict = mvr_export::export(&services.db.0, files, &resources, &venue.id, false).await;
    assert!(
        matches!(strict, Err(mvr_export::ExportError::Omits(ref omissions)) if omissions.len() == 2 && omissions.iter().all(|o| o.why == mvr_export::Why::MissingMultipatch))
    );
    let partial = mvr_export::export(&services.db.0, files, &resources, &venue.id, true)
        .await
        .unwrap();
    for light in partial.mvr.objects().iter().filter(|o| o.kind == "Fixture") {
        assert!(light.multipatch.is_none() && light.fixture_id.is_some());
    }
    stage.restore(&rows, &patch).await.unwrap();
    let file = exported(&services, &venue.id).await;
    let again = imported(&services, file).await.venue;
    check(&held(&services, &again.id).await.1);
    let mut access = VenueAccess::<Read>::read(&services.db.0, VenueResource::Venue(&venue.id))
        .await
        .unwrap();
    let template = venue_template::of(&mut access).await.unwrap();
    drop(access);
    let copy = venue_template::create(&services.db.0, template)
        .await
        .unwrap();
    check(&held(&services, &copy.id).await.1);
}

/// A light with one on its head, a truss on its base and one on a part it does
/// not have, which each carry another light, and scenery and a group, which
/// cannot be on any.
fn mounted() -> Vec<u8> {
    let on = |link: &str| format!("<ChildPosition>{link}</ChildPosition>");
    let model = drawing(r#"<Geometry3D fileName="riser.glb"/>"#);
    let eye = r#"<GDTFSpec>Probe.gdtf</GDTFSpec><GDTFMode>Standard</GDTFMode>"#;
    let turned = "<Matrix>{0,1,0}{-1,0,0}{0,0,1}{50,0,-200}</Matrix>";
    let carried = |name| list(&[fixture(name, 20.0, 0, "")]);
    let held = list(&[
        element(
            "Fixture",
            "eye",
            turned,
            &(on("Base.Yoke.Head") + eye + &model),
        ),
        element(
            "Truss",
            "pole",
            &at(0.0, 0.0, 100.0),
            &(on("Base") + &model + &carried("rider")),
        ),
        element(
            "Truss",
            "lost",
            &at(0.0, 0.0, 100.0),
            &(on("Base.Nope") + &model + &carried("adrift")),
        ),
        element(
            "SceneObject",
            "box",
            &at(0.0, 0.0, 100.0),
            &(on("Base.Yoke.Head") + &model),
        ),
        element(
            "GroupObject",
            "set",
            &at(0.0, 0.0, 100.0),
            &(on("Head") + &list(&[])),
        ),
    ]);
    let layer = element(
        "Layer",
        "Rig",
        "",
        &list(&[fixture("left", -1000.0, 1, &held)]),
    );
    let xml = format!(
        r#"<GeneralSceneDescription verMajor="1" verMinor="6"><Scene><Layers>{layer}</Layers></Scene></GeneralSceneDescription>"#
    );
    crate::mvr_import::tests::archive(&[
        ("GeneralSceneDescription.xml", xml.as_bytes()),
        ("Probe.gdtf", &crate::mvr_import::tests::head()),
        ("riser.glb", &riser()),
    ])
}

/// Each object's place by what it is in and on, as the file writes it.
pub(crate) fn mounting(mvr: &[u8]) -> BTreeMap<String, (Option<String>, luma_mvr::Matrix)> {
    let mvr = Mvr::read(mvr.to_vec()).unwrap();
    let objects = mvr.objects().iter();
    objects
        .map(|o| (o.name.clone(), (o.child_position.clone(), o.matrix)))
        .collect()
}

#[track_caller]
fn near(at: [f64; 3], want: [f64; 3]) {
    let (at, want) = (DVec3::from(at), DVec3::from(want));
    assert!(at.distance(want) < 1e-6, "{at} for {want}");
}

#[tokio::test]
async fn what_is_on_a_part_of_a_light_stays_on_it_through_files_edits_and_undo() {
    let directory = tempfile::tempdir().unwrap();
    let services = library(directory.path()).await;
    let made = imported(&services, mounted()).await;
    let warned = |name: &str, warning: Warning| {
        let found = &made.left_out.objects;
        assert!(found.contains(&(name.into(), warning)), "{found:?}");
    };
    warned("eye", Warning::Rides("Base.Yoke.Head".into()));
    let nope = "Base.Nope".to_owned();
    warned("lost", Warning::ChildPosition(nope, LinkError::Unknown));
    for name in ["box", "set"] {
        warned(name, Warning::Ignored("ChildPosition".into()));
    }
    assert!(!made.left_out.objects.iter().any(|(name, _)| name == "pole"));

    let venue = made.venue.id;
    let resources = resources();
    let stage = Stage::new(&services.db.0, &resources, &venue);
    let (rows, patch) = held(&services, &venue).await;
    let id = |name: &str| named(&rows, name).id.clone();
    let place = async |name: &str| {
        let solved = stage.resolved().await.unwrap();
        let node = solved.nodes.into_iter().find(|n| n.id == id(name));
        node.unwrap().position
    };
    // The head is 0.4 m under the base, and a light is placed by its own
    // head, as far under its own base. The stage's X is the file's turned over.
    near(place("eye").await, [0.95, 0.0, 2.0]);
    near(place("pole").await, [1.0, 0.0, 3.1]);
    near(place("lost").await, [1.0, 0.0, 3.1]);
    near(place("set").await, [1.0, 0.0, 3.1]);
    near(place("box").await, [1.0, 0.0, 3.1]);

    // Every matrix goes out from the part it came in from.
    let came = mounting(&mounted());
    let first = exported(&services, &venue).await;
    let went = mounting(&first);
    for (name, (on, matrix)) in &came {
        let on = on.as_ref().filter(|_| !["box", "set"].contains(&&**name));
        assert_eq!(on, went[name].0.as_ref(), "{name}");
        for (a, b) in matrix.0.iter().zip(went[name].1 .0) {
            assert!(DVec3::from(*a).distance(b.into()) < 1e-6, "{name}");
        }
    }
    assert_eq!(hierarchy(&mounted()), hierarchy(&first));
    let kinds = said(&first);
    for (name, came) in said(&mounted()) {
        assert_eq!(came.kind, kinds[&name].kind, "{name}");
    }
    let again = imported(&services, first.clone()).await.venue;
    assert_eq!(went, mounting(&exported(&services, &again.id).await));

    // Aiming the light takes along what is on its head, in the same place on
    // the head, and leaves what is on its base.
    let aim = [("pan", 0.4), ("tilt", 0.9)].map(|(k, v)| (k.to_owned(), v));
    stage
        .set_params(&id("left"), aim.into(), None, Frame::Stored)
        .await
        .unwrap();
    near(place("pole").await, [1.0, 0.0, 3.1]);
    assert!(DVec3::from(place("eye").await).distance(DVec3::new(0.95, 0.0, 2.0)) > 0.1);
    let aimed = mounting(&exported(&services, &venue).await);
    assert_eq!(aimed["eye"], went["eye"]);
    let unaimed = ["pan", "tilt"].map(|k| (k.to_owned(), 0.0));
    stage
        .set_params(&id("left"), unaimed.into(), None, Frame::Stored)
        .await
        .unwrap();

    // Moved, it is still on the part. With no part there is nothing to
    // measure a move from, and nothing can be put on one.
    let to = LocalTransform::new(DVec3::X, DQuat::IDENTITY).unwrap();
    stage.move_free(&[(id("eye"), to)]).await.unwrap();
    let on = |rows: &VenueGraphRows, name: &str| match &named(rows, name).placement {
        Some(Edge {
            attachment: Attachment::Free { at, geometry },
            ..
        }) => (*at, geometry.clone()),
        other => panic!("{other:?}"),
    };
    let (moved, _) = held(&services, &venue).await;
    assert_eq!(on(&moved, "eye"), (to, Some("Base.Yoke.Head".into())));
    assert!(stage.move_free(&[(id("lost"), to)]).await.is_err());
    let mut edge = named(&rows, "pole").placement.clone().unwrap();
    edge.attachment = Attachment::Free {
        at: to,
        geometry: Some("Nope".into()),
    };
    assert!(stage.rehang(&id("pole"), edge.clone()).await.is_err());
    // Nor can scenery be on one, by an edit or by the rows of one.
    edge.attachment = Attachment::Free {
        at: to,
        geometry: Some("Base".into()),
    };
    for name in ["box", "set"] {
        assert!(stage.rehang(&id(name), edge.clone()).await.is_err());
        let mut rows = rows.clone();
        let node = rows.nodes.iter_mut().find(|node| node.id == id(name));
        node.unwrap().placement = Some(edge.clone());
        assert!(stage.restore(&rows, &patch).await.is_err());
    }
    stage.rehang(&id("pole"), edge).await.unwrap();

    // Undo, of that and of deleting the light, puts every link back.
    stage.restore(&rows, &patch).await.unwrap();
    assert_eq!(first, exported(&services, &venue).await);
    stage.delete_subtrees(&[id("left")]).await.unwrap();
    stage.restore(&rows, &patch).await.unwrap();
    assert_eq!(first, exported(&services, &venue).await);

    // Hung on the light itself it is on no part, and a copy is on the copy.
    stage
        .rehang(&id("pole"), Edge::free(id("left"), to))
        .await
        .unwrap();
    let (rows, _) = held(&services, &venue).await;
    assert_eq!(on(&rows, "pole"), (to, None));
    stage.delete_subtrees(&[id("lost")]).await.unwrap();
    let root = rows.nodes.iter().find(|n| n.kind == "venue").unwrap();
    let floor = luma_scene::venue::FLOOR_SOCKET;
    let clamp = luma_scene::catalog::FIXTURE_CLAMP_SOCKET;
    stage
        .rehang(&id("left"), Edge::mated(&root.id, clamp, floor, 0.0))
        .await
        .unwrap();
    let copy = stage
        .duplicate(&id("left"), &root.id, floor, false)
        .await
        .unwrap();
    let (rows, _) = held(&services, &venue).await;
    let copied = rows.nodes.iter().filter_map(|n| n.placement.as_ref());
    let copied: Vec<_> = copied.filter(|e| e.parent == copy.node_id).collect();
    assert!(copied.iter().any(|edge| matches!(&edge.attachment,
        Attachment::Free { geometry: Some(link), .. } if link == "Base.Yoke.Head")));
}

/// A light whose file or mode Luma cannot read still keeps what is on its
/// parts on them, for a build that can.
#[tokio::test]
async fn a_part_of_a_light_that_cannot_be_read_is_kept_by_name() {
    let mvr = Mvr::read(mounted()).unwrap();
    let xml = String::from_utf8(mvr.file(luma_mvr::SCENE).unwrap()).unwrap();
    // The first is the mode of the light that the others are on.
    let xml = xml.replacen("Standard", "Unheard of", 1);
    assert!(xml.contains("Unheard of"));
    let file = crate::mvr_import::tests::archive(&[
        (luma_mvr::SCENE, xml.as_bytes()),
        ("Probe.gdtf", &crate::mvr_import::tests::head()),
        ("riser.glb", &riser()),
    ]);
    let directory = tempfile::tempdir().unwrap();
    let services = library(directory.path()).await;
    let made = imported(&services, file.clone()).await;
    let went = mounting(&exported(&services, &made.venue.id).await);
    for (name, (on, matrix)) in mounting(&file) {
        if !["box", "set"].contains(&&*name) {
            assert_eq!(went[&name].0, on, "{name}");
        }
        for (a, b) in matrix.0.iter().zip(went[&name].1 .0) {
            assert!(DVec3::from(*a).distance(b.into()) < 1e-6, "{name}");
        }
    }
}

/// Scenery clamped to a truss on a part of a light goes with it, which no MVR
/// can say. It is never written as if it did without a word.
#[tokio::test]
async fn scenery_that_goes_with_a_part_of_a_light_is_not_written_silently() {
    let directory = tempfile::tempdir().unwrap();
    let services = library(directory.path()).await;
    let venue = imported(&services, mounted()).await.venue.id;
    let (rows, _) = held(&services, &venue).await;
    let [arm, shelf] = [(); 2].map(|()| Uuid::new_v4().to_string());
    let on = Edge {
        parent: named(&rows, "left").id.clone(),
        sibling_order: None,
        attachment: Attachment::Free {
            at: LocalTransform::IDENTITY,
            geometry: Some("Base".into()),
        },
    };
    let mut access = write(&services, &venue).await;
    for (id, label, edge) in [
        (&arm, "arm", on),
        (
            &shelf,
            "shelf",
            Edge::mated(&arm, "edge_left", "edge_right", 0.0),
        ),
    ] {
        let catalog_ref = Some("stage_lab/stage_praticavel_2x1x1.glb");
        venue_graph_db::insert_node_with_id(
            &mut access,
            id,
            "piece",
            catalog_ref,
            Some(label),
            Some(&edge),
        )
        .await
        .unwrap();
    }
    venue_graph_db::set_role(&mut access, &arm, Some(NodeRole::Truss))
        .await
        .unwrap();
    venue_graph::commit_graph(access).await.unwrap();

    let (files, resources) = (services.venue_files(), resources());
    let strict = mvr_export::export(&services.db.0, files, &resources, &venue, false).await;
    let Err(mvr_export::ExportError::Omits(told)) = strict else {
        panic!("{strict:?}");
    };
    let told: Vec<_> = told.iter().map(|o| (o.name.as_str(), &o.why)).collect();
    assert_eq!(told, [("shelf", &mvr_export::Why::OnGeometry)]);
    let partial = mvr_export::export(&services.db.0, files, &resources, &venue, true)
        .await
        .unwrap();
    let went = mounting(partial.mvr.bytes());
    assert_eq!(went["arm"].0.as_deref(), Some("Base"));
    assert_eq!(went["shelf"].0, None);
    let kinds = said(partial.mvr.bytes());
    assert_eq!(
        (&*kinds["arm"].kind, &*kinds["shelf"].kind),
        ("Truss", "SceneObject")
    );
}

/// The solve has what rides on a moving part, or on one that is not there,
/// only at rest. An aim worked out from that would point it somewhere else.
#[tokio::test]
async fn only_a_light_that_stays_where_it_is_solved_is_aimed() {
    let directory = tempfile::tempdir().unwrap();
    let services = library(directory.path()).await;
    let venue = imported(&services, mounted()).await.venue.id;
    let (rows, _) = held(&services, &venue).await;
    let head = |name: &str| format!("{}:0", named(&rows, name).id);
    let all = ["left", "rider", "eye", "adrift"].map(head);
    let mut access = VenueAccess::<Read>::read(&services.db.0, VenueResource::Venue(&venue))
        .await
        .unwrap();
    let ids = all.iter().map(String::as_str);
    let rig = crate::eval::aim::Rig::load(&mut access, &resources(), ids)
        .await
        .unwrap();
    let aimed = all.map(|id| rig.head(&id).is_some());
    assert_eq!(aimed, [true, true, false, false]);
    drop(access);

    // Nor is its rest aim worked out, or that of anything named with it.
    let resources = resources();
    let stage = Stage::new(&services.db.0, &resources, &venue);
    let id = |name: &str| named(&rows, name).id.clone();
    let down = crate::services::stage_ops::AimTarget::At([0.0, 3.0, 0.0]);
    for astray in ["eye", "adrift"] {
        assert!(stage.aim(&[id("left"), id(astray)], &down).await.is_err());
    }
    assert_eq!(stage.rows().await.unwrap().params, rows.params);
    stage.aim(&[id("left"), id("rider")], &down).await.unwrap();
    assert!(stage.rows().await.unwrap().params.contains_key(&id("left")));
}

/// A projector on a moving part is not where the solve has it once the show
/// runs, so it gives no light, not even a test pattern.
#[tokio::test]
async fn a_laser_on_a_part_that_moves_stays_dark() {
    use crate::laser::LaserRig;
    use crate::models::fixtures::LASER_PROJECTOR_PATH;

    let directory = tempfile::tempdir().unwrap();
    let services = library(directory.path()).await;
    let venue = imported(&services, mounted()).await.venue.id;
    let (rows, _) = held(&services, &venue).await;
    let left = &named(&rows, "left").id;
    // The light's own front is upstage, so facing the house is behind it.
    let turn = DQuat::from_rotation_x(-std::f64::consts::FRAC_PI_2);
    let house = LocalTransform::new(DVec3::ZERO, turn).unwrap();
    let mut lasers = Vec::new();
    let mut access = write(&services, &venue).await;
    for (link, dark) in [
        (None, false),
        (Some("Base"), false),
        (Some("Head"), true),
        (Some("Base.Nope"), true),
    ] {
        let placement = Edge {
            parent: left.clone(),
            sibling_order: None,
            attachment: Attachment::Free {
                at: house,
                geometry: link.map(str::to_owned),
            },
        };
        let laser = crate::services::fixture_create::create(
            &mut access,
            &mut Default::default(),
            crate::services::fixture_create::NewFixture {
                manufacturer: "Luma",
                model: "Laser",
                mode_name: "",
                fixture_path: LASER_PROJECTOR_PATH,
                catalog_ref: Some(LASER_PROJECTOR_PATH),
                channels: 0,
                footprint: None,
                pinned: false,
                name: crate::services::fixture_create::Naming::Minted(None),
                placement,
            },
        )
        .await
        .unwrap();
        lasers.push((laser.id, link, dark));
    }
    let rig = LaserRig::load(&mut access, &resources()).await.unwrap();
    assert_eq!(rig.projectors.len(), lasers.len());
    for (id, link, dark) in lasers {
        let frames = rig.solve_testing_at(&Default::default(), Some(&id), 0.0);
        assert_eq!(frames.is_empty(), dark, "{link:?}");
    }
}

#[tokio::test]
async fn each_break_keeps_its_address_and_reserves_its_own_channels() {
    use crate::mvr_import::tests::archive;

    // No drivable head. The two breaks are 400 and 301 channels, leaving a
    // gap in the numbering. An address list may be in either order.
    let gdtf = archive(&[(
        "description.xml",
        br#"<GDTF DataVersion="1.2">
    <FixtureType Name="Panel"><Geometries><Geometry Name="Body"/></Geometries>
    <DMXModes><DMXMode Name="Standard" Geometry="Body"><DMXChannels>
    <DMXChannel DMXBreak="1" Offset="400" Geometry="Body"/>
    <DMXChannel DMXBreak="3" Offset="301" Geometry="Body"/>
    </DMXChannels></DMXMode></DMXModes></FixtureType></GDTF>"#,
    )]);
    let panel = |name, addresses: &[(u32, u32)]| {
        let entries: String = addresses
            .iter()
            .map(|(n, a)| format!(r#"<Address break="{n}">{a}</Address>"#))
            .collect();
        fixture(name, 0., 1, "").replace(r#"<Address break="0">1</Address>"#, &entries)
    };
    let lights = list(&[
        panel("wide", &[(2, 513), (0, 1)]),
        // The second block collides with wide's last slot. Neither is claimed.
        panel("collision", &[(0, 1025), (2, 724)]),
        panel("one based", &[(1, 1025), (3, 1537)]),
        panel("bad", &[(0, 2049), (2, 3000)]),
        panel("duplicate", &[(0, 2049), (0, 2561)]),
        panel("partial", &[(2, 2049)]),
    ]);
    let layer = element("Layer", "Rig", "", &lights);
    let xml = format!(
        r#"<GeneralSceneDescription verMajor="1" verMinor="6"><Scene><Layers>{layer}</Layers></Scene></GeneralSceneDescription>"#
    );
    let file = archive(&[
        ("GeneralSceneDescription.xml", xml.as_bytes()),
        ("Probe.gdtf", &gdtf),
    ]);
    let dir = tempfile::tempdir().unwrap();
    let services = library(dir.path()).await;
    let made = imported(&services, file).await;
    for (name, warning) in [
        ("collision", Warning::Overlap(724)),
        ("one based", Warning::RenumberedBreaks),
        ("bad", Warning::BadAddress(3000)),
        ("duplicate", Warning::ConflictingBreaks),
        ("partial", Warning::PartialPatch),
    ] {
        assert!(
            made.left_out.objects.contains(&(name.into(), warning)),
            "{:?}",
            made.left_out.objects
        );
    }
    let check = |rows: &[PatchedFixture]| {
        assert_eq!(rows.len(), 6);
        for row in rows {
            assert_eq!(row.num_channels, 701);
            let blocks: Vec<_> = row
                .patch
                .blocks()
                .iter()
                .map(|(n, at)| (*n, at.universe(), at.address(), at.channels()))
                .collect();
            let expected = match row.label.as_deref().unwrap() {
                "wide" => vec![(0, 1, 1, 400), (2, 2, 1, 301)],
                "one based" => vec![(0, 3, 1, 400), (2, 4, 1, 301)],
                "partial" => vec![(2, 5, 1, 301)],
                _ => vec![],
            };
            assert_eq!(blocks, expected);
            assert_eq!(row.address_pinned, !blocks.is_empty());
        }
    };
    check(&held(&services, &made.venue.id).await.1);
    let output = exported(&services, &made.venue.id).await;
    let again = imported(&services, output).await;
    check(&held(&services, &again.venue.id).await.1);
}

#[tokio::test]
async fn a_split_fixture_keeps_its_housing_even_without_an_address() {
    use crate::fixtures::gdtf::tests::breaks::wide_file;
    use crate::mvr_import::tests::archive;
    let gdtf = wide_file();
    let lights = list(&[
        fixture("panel", 0.0, 1, "")
            .replace("Standard", "Wide")
            .replace(
                "</Addresses>",
                r#"<Address break="1">513</Address></Addresses>"#,
            ),
        fixture("loose", 1000.0, 1, "")
            .replace("Standard", "Wide")
            .replace(r#"<Address break="0">1</Address>"#, ""),
    ]);
    let layer = element("Layer", "Rig", "", &lights);
    let xml = format!(
        r#"<GeneralSceneDescription verMajor="1" verMinor="6"><Scene><Layers>{layer}</Layers></Scene></GeneralSceneDescription>"#
    );
    let source = archive(&[
        ("GeneralSceneDescription.xml", xml.as_bytes()),
        ("Probe.gdtf", &gdtf),
    ]);
    let dir = tempfile::tempdir().unwrap();
    let services = library(dir.path()).await;
    let made = imported(&services, source.clone()).await;
    let (rows, patch) = held(&services, &made.venue.id).await;
    assert_eq!(patch.len(), 2);
    for light in &patch {
        let name = light.label.as_deref().unwrap();
        assert_eq!(
            named(&rows, name).catalog_ref.as_ref(),
            Some(&light.fixture_path)
        );
        assert_eq!(
            light.patch.blocks().len(),
            if name == "panel" { 2 } else { 0 }
        );
    }
    let output = said(&exported(&services, &made.venue.id).await);
    for (name, object) in said(&source) {
        object.same(&output[&name]);
    }
}
