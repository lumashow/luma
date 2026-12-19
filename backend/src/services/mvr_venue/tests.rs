use std::io::Write;
use std::path::Path;

use glam::{DAffine3, DVec3};
use zip::write::SimpleFileOptions;
use zip::ZipWriter;

use super::*;
use crate::dispatch::AppServices;
use crate::services::stage_ops::Stage;

fn at(x: f64, y: f64, z: f64) -> String {
    format!("<Matrix>{{1,0,0}}{{0,1,0}}{{0,0,1}}{{{x},{y},{z}}}</Matrix>")
}

fn fixture(uuid: &str, x: f64, address: u32, children: &str) -> String {
    format!(
        r#"<Fixture uuid="{uuid}" name="{uuid}">{}<GDTFSpec>Probe.gdtf</GDTFSpec><GDTFMode>Standard</GDTFMode>
<Addresses><Address break="0">{address}</Address></Addresses>{children}</Fixture>"#,
        at(x, 0.0, 3000.0)
    )
}

/// Two patched lights, one with an object hung from it and one with an object
/// mounted on its head, a light on channels already taken, one with no address,
/// one that runs off its universe, one whose GDTF is not in the file, and a
/// group with a set piece.
pub(crate) fn rig() -> Vec<u8> {
    let cube = format!(
        r#"<ChildList><SceneObject uuid="flag" name="flag">{}</SceneObject></ChildList>"#,
        at(0.0, 0.0, -500.0)
    );
    let hood = format!(
        r#"<ChildList><SceneObject uuid="hood" name="hood">{}<ChildPosition>Head</ChildPosition></SceneObject></ChildList>"#,
        at(0.0, 0.0, -200.0)
    );
    let objects = [
        fixture("left", -1000.0, 1, &hood),
        fixture("right", 1000.0, 513, &cube),
        fixture("shared", 0.0, 3, ""),
        fixture("spare", 2000.0, 0, ""),
        fixture("over", 3000.0, 510, ""),
        fixture("lost", 4000.0, 100, "").replace("Probe.gdtf", "Gone.gdtf"),
        format!(
            r#"<GroupObject uuid="set" name="set">{}<ChildList><SceneObject uuid="riser" name="riser">{}</SceneObject></ChildList></GroupObject>"#,
            at(0.0, 2000.0, 0.0),
            at(500.0, 0.0, 400.0)
        ),
    ]
    .concat();
    let xml = format!(
        r#"<GeneralSceneDescription verMajor="1" verMinor="6"><Scene><Layers>
<Layer uuid="layer" name="Layer"><ChildList>{objects}</ChildList></Layer></Layers></Scene></GeneralSceneDescription>"#
    );
    let gdtf = imported::test_file("Probe", &[("Standard", 4)]);
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, data) in [
        ("GeneralSceneDescription.xml", xml.as_bytes()),
        ("Probe.gdtf", &gdtf),
        ("notes.vendor", b"kept as it is"),
    ] {
        zip.start_file(name, SimpleFileOptions::default()).unwrap();
        zip.write_all(data).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

async fn library(directory: &Path) -> AppServices {
    let resources = crate::resources::source_resources_root().expect("the shipped bundle");
    crate::test_support::signed_in(directory, resources).await
}

async fn imported_rig(services: &AppServices) -> Imported {
    import(&services.db.0, services.venue_files(), "Probe rig", rig())
        .await
        .unwrap()
}

async fn exported(services: &AppServices, venue_id: &str) -> Result<Vec<u8>, CommandError> {
    export(&services.db.0, services.venue_files(), venue_id).await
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
    found.unwrap()
}

/// Where each object of an archive stands in the file's world.
pub(crate) fn world(mvr: &[u8]) -> HashMap<String, DVec3> {
    let mvr = Mvr::read(mvr.to_vec()).unwrap();
    let mut placed: Vec<DAffine3> = Vec::new();
    let mut world = HashMap::new();
    for object in mvr.objects() {
        let [u, v, w, o] = object.matrix.0.map(DVec3::from_array);
        let parent = object.parent.map_or(DAffine3::IDENTITY, |p| placed[p]);
        placed.push(parent * DAffine3::from_cols(u, v, w, o));
        world.insert(object.uuid.clone(), placed.last().unwrap().translation);
    }
    world
}

/// Move a node by `by` in its parent's frame.
async fn nudge(services: &AppServices, venue_id: &str, name: &str, by: DVec3) {
    let (rows, _) = held(services, venue_id).await;
    let node = named(&rows, name);
    let Some(Edge {
        attachment: Attachment::Free(from),
        ..
    }) = &node.placement
    else {
        panic!("{node:?}");
    };
    let to = DMat4::from_translation(by) * from.matrix();
    let resources = crate::resources::source_resources_root().unwrap();
    Stage::new(&services.db.0, &resources, venue_id)
        .move_free(&[(node.id.clone(), LocalTransform::from_matrix(to).unwrap())])
        .await
        .unwrap();
}

#[tokio::test]
async fn every_light_is_imported_as_one_and_patched_where_it_can_be() {
    let directory = tempfile::tempdir().unwrap();
    let services = library(directory.path()).await;
    let made = imported_rig(&services).await;
    let (rows, patch) = held(&services, &made.venue.id).await;

    let archive = FileHash::of(&rig());
    let mut lights: Vec<_> = patch
        .iter()
        .map(|row| {
            (
                row.label.clone().unwrap(),
                row.universe.zip(row.address),
                row.num_channels,
                row.address_pinned,
            )
        })
        .collect();
    lights.sort();
    assert_eq!(
        lights,
        [
            ("left".into(), Some((1, 1)), 4, true),
            ("lost".into(), None, 0, false),
            ("over".into(), None, 4, false),
            ("right".into(), Some((2, 1)), 4, true),
            ("shared".into(), None, 4, false),
            ("spare".into(), None, 4, false),
        ]
    );
    for row in &patch {
        let node = rows.nodes.iter().find(|node| node.id == row.id).unwrap();
        assert_eq!(node.kind, "fixture");
        let definition = crate::fixtures::definition(directory.path(), &row.fixture_path);
        if row.label.as_deref() == Some("lost") {
            assert!(definition.is_err());
            assert_eq!(row.fixture_path, "");
            assert_eq!(node.catalog_ref, Some(format!("mvr:{archive}/lost")));
            assert_eq!((&*row.model, &*row.mode_name), ("Gone.gdtf", "Standard"));
        } else {
            assert_eq!(definition.unwrap().model, "Probe");
            assert_eq!(node.catalog_ref.as_ref(), Some(&row.fixture_path));
        }
    }

    for name in ["set", "riser", "flag", "Layer"] {
        let node = named(&rows, name);
        assert_eq!(node.kind, "piece", "{name}");
        let uuid = if name == "Layer" { "layer" } else { name };
        assert_eq!(node.catalog_ref, Some(format!("mvr:{archive}/{uuid}")));
    }
    assert_eq!(
        named(&rows, "riser").placement.as_ref().unwrap().parent,
        named(&rows, "set").id
    );
    // Nothing hangs from a light.
    assert_eq!(
        named(&rows, "flag").placement.as_ref().unwrap().parent,
        named(&rows, "Layer").id
    );
    for (name, warning) in [
        ("shared", Warning::Overlap(3)),
        ("spare", Warning::Unpatched),
        ("over", Warning::BadAddress(510)),
    ] {
        assert!(made
            .warnings
            .contains(&(named(&rows, name).id.clone(), warning)));
    }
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
    let venue = imported_rig(&services).await.venue;
    let resources = crate::resources::source_resources_root().unwrap();
    let stage = Stage::new(&services.db.0, &resources, &venue.id);
    let (rows, _) = held(&services, &venue.id).await;
    let ids = ["spare", "shared", "lost"].map(|name| named(&rows, name).id.clone());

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
    assert_eq!(held(&services, &venue.id).await.1.len(), 3);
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
    let unpatched = copies.iter().filter(|row| row.address.is_none()).count();
    assert_eq!((copies.len(), unpatched), (6, 4));
}

#[tokio::test]
async fn an_untouched_venue_exports_the_archive_it_came_from() {
    let directory = tempfile::tempdir().unwrap();
    let services = library(directory.path()).await;
    let venue = imported_rig(&services).await.venue;
    drop(services);

    let resources = crate::resources::source_resources_root().unwrap();
    let services = crate::test_support::signed_out(directory.path(), resources).await;
    assert!(exported(&services, &venue.id).await.unwrap() == rig());
}

#[tokio::test]
async fn a_moved_light_is_exported_where_it_stands_and_nothing_else_moves() {
    let directory = tempfile::tempdir().unwrap();
    let services = library(directory.path()).await;
    let venue = imported_rig(&services).await.venue;
    let before = held(&services, &venue.id).await.1;

    // A metre up in the room, which is a metre of the file's Z.
    nudge(&services, &venue.id, "right", DVec3::Y).await;
    let out = exported(&services, &venue.id).await.unwrap();

    let (was, is) = (world(&rig()), world(&out));
    for (uuid, position) in &was {
        let moved = if uuid == "right" {
            DVec3::Z * 1000.0
        } else {
            DVec3::ZERO
        };
        let expected = *position + moved;
        let actual = is[uuid];
        assert!(
            actual.abs_diff_eq(expected, 1e-6),
            "{actual:?} != {expected:?}"
        );
    }
    let (mvr, original) = (Mvr::read(out).unwrap(), Mvr::read(rig()).unwrap());
    for name in ["Probe.gdtf", "notes.vendor"] {
        assert_eq!(mvr.file(name).unwrap(), original.file(name).unwrap());
    }
    let patch = |mvr: &Mvr| {
        let objects = mvr.objects().iter();
        objects.map(|o| o.addresses.clone()).collect::<Vec<_>>()
    };
    assert_eq!(patch(&mvr), patch(&original));
    assert_eq!(held(&services, &venue.id).await.1.len(), before.len());
}

/// The matrix of an object on a part of its parent is from that part, so one
/// worked out from the parent would put it somewhere else.
#[tokio::test]
async fn an_object_on_a_part_of_a_light_is_exported_only_where_the_file_has_it() {
    let directory = tempfile::tempdir().unwrap();
    let services = library(directory.path()).await;
    let venue = imported_rig(&services).await.venue;

    for moved in ["left", "hood"] {
        nudge(&services, &venue.id, moved, DVec3::Y).await;
        let refused = exported(&services, &venue.id).await.unwrap_err();
        assert!(refused.to_string().contains("hood is mounted"), "{refused}");

        nudge(&services, &venue.id, moved, DVec3::NEG_Y).await;
        assert!(exported(&services, &venue.id).await.unwrap() == rig());
    }
}

#[tokio::test]
async fn an_edit_the_archive_cannot_hold_is_refused() {
    let directory = tempfile::tempdir().unwrap();
    let services = library(directory.path()).await;
    let refused = |sql: &'static str| {
        let services = &services;
        async move {
            let venue = imported_rig(services).await.venue;
            let (rows, _) = held(services, &venue.id).await;
            sqlx::query(sql)
                .bind(&named(&rows, "left").id)
                .execute(&services.db.0)
                .await
                .unwrap();
            exported(services, &venue.id).await.unwrap_err().to_string()
        }
    };
    let renamed = refused("UPDATE venue_nodes SET label = 'key' WHERE id = ?").await;
    assert!(renamed.contains("left was renamed"), "{renamed}");
    let repatched = refused("UPDATE fixtures SET address = 100 WHERE id = ?").await;
    assert!(repatched.contains("left was repatched"), "{repatched}");
    let added = refused(
        "INSERT INTO venue_nodes (id, uid, venue_id, kind, label, parent_id, transform)
         SELECT 'new', uid, venue_id, 'piece', 'crate', parent_id, transform
         FROM venue_nodes WHERE id = ?",
    )
    .await;
    assert!(added.contains("crate was added"), "{added}");
    let removed = refused("DELETE FROM venue_nodes WHERE id = ?").await;
    assert!(removed.contains("left was removed"), "{removed}");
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

    let made = import(&services.db.0, services.venue_files(), "Probe rig", rig()).await;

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
