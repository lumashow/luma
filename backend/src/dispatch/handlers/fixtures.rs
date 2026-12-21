use std::path::PathBuf;

use crate::database::local::fixtures as fixtures_db;
use crate::database::local::venue_access::{Read, VenueAccess, VenueResource, Write};
use crate::database::local::venue_graph::rig_changed;
use crate::dispatch::AppServices;
use crate::error::CommandError;
use crate::fixtures::imported;
use crate::fixtures::library::Package;
use crate::models::fixtures::{
    FixtureDefinition, FixtureEntry, GdtfImport, PatchedFixture, SkippedMode,
};
use crate::models::patch::{AutoPatchReport, UniverseCell};
use crate::services::fixture_create;
use crate::services::fixtures as fixture_service;
use crate::services::patch as patch_service;
use crate::sync::triggers::Attribution;

pub async fn get_patched_fixtures(
    services: &AppServices,
    venue_id: String,
) -> Result<Vec<PatchedFixture>, CommandError> {
    let mut access =
        VenueAccess::<Read>::read(&services.db.0, VenueResource::Venue(&venue_id)).await?;
    let fixtures = fixtures_db::get_patched_fixtures(&mut access).await?;
    publish_patch(services, fixtures.clone());
    Ok(fixtures)
}

/// Build the in-memory index of the bundled fixture definitions. Returns how
/// many were indexed; [`search_fixtures`] fails until this has run.
pub async fn initialize_fixtures(services: &AppServices) -> Result<usize, CommandError> {
    Ok(fixture_service::initialize_fixtures(&services.resources_root, &services.fixtures).await?)
}

/// Copy the GDTF file at `path` into the venue and say which fixtures it adds,
/// one per mode, and which modes it has that Luma cannot drive. A file with
/// none it can is refused, so that nothing unusable is stored.
pub async fn import_gdtf(
    services: &AppServices,
    venue_id: String,
    path: String,
) -> Result<GdtfImport, CommandError> {
    let (added, modes) = fixture_service::import_gdtf(
        services.venue_files(),
        &venue_id,
        PathBuf::from(path),
        Attribution::PERSON,
    )
    .await?;
    Ok(gdtf_import(added, modes))
}

/// [`search_fixtures`] for what the library offers as a download. These are
/// placed only once [`acquire_fixture_package`] has added them to a venue.
pub async fn search_fixture_packages(
    services: &AppServices,
    query: String,
    offset: usize,
    limit: usize,
) -> Result<Vec<Package>, CommandError> {
    let found = fixture_service::search_packages(&services.resources_root, &query)?;
    Ok(found.into_iter().skip(offset).take(limit).collect())
}

/// Download the package into the venue and import it, as [`import_gdtf`] does
/// a file the person chose.
pub async fn acquire_fixture_package(
    services: &AppServices,
    venue_id: String,
    package_id: String,
) -> Result<GdtfImport, CommandError> {
    let (added, modes) = fixture_service::acquire_package(
        services.venue_files(),
        &services.resources_root,
        &venue_id,
        &package_id,
        Attribution::PERSON,
    )
    .await?;
    Ok(gdtf_import(added, modes))
}

fn gdtf_import(added: Vec<FixtureEntry>, modes: imported::Modes) -> GdtfImport {
    let skipped = modes
        .into_iter()
        .filter_map(|(name, definition)| {
            let why = definition.err()?;
            // Most reasons open with the fixture and the mode.
            let reason = match why.split_once(&format!("{name:?}: ")) {
                Some((_, reason)) => reason.to_owned(),
                None => why,
            };
            Some(SkippedMode { name, reason })
        })
        .collect();
    GdtfImport { added, skipped }
}

/// Search the bundled definitions, building the index if this is the first ask.
/// With a venue, the fixtures it imported are found too.
///
/// "Not initialized yet" was an error every caller had to know to pre-empt with
/// a call it could not have known to make — and the index is derived from a
/// directory that does not change while the app runs, so there was never a
/// decision behind it. [`initialize_fixtures`] stays as the way to *rebuild*
/// one deliberately.
pub async fn search_fixtures(
    services: &AppServices,
    query: String,
    offset: usize,
    limit: usize,
    venue_id: Option<String>,
) -> Result<Vec<FixtureEntry>, CommandError> {
    if !services.fixtures.is_indexed() {
        fixture_service::initialize_fixtures(&services.resources_root, &services.fixtures).await?;
    }
    let imported = match venue_id {
        Some(venue_id) => {
            let venue = VenueResource::Venue(&venue_id);
            let mut access = VenueAccess::<Read>::read(&services.db.0, venue).await?;
            imported::entries(&mut access).await?
        }
        None => Vec::new(),
    };
    Ok(fixture_service::search_fixtures(
        &imported,
        query,
        offset,
        limit,
        &services.fixtures,
    )?)
}

pub async fn get_fixture_definition(
    services: &AppServices,
    path: String,
) -> Result<FixtureDefinition, CommandError> {
    // An imported fixture is its venue's, so this account must be in it. A file
    // not here yet is not waited for: `sync::media` downloads it, and says so.
    if let Some(named) = imported::parse(&path) {
        services
            .venue_files()
            .resolve(named.venue_id, &named.hash)
            .await?;
    }
    let root = services.resources_root.clone();
    let definition = tokio::task::spawn_blocking(move || crate::fixtures::placed(&root, &path))
        .await
        .map_err(|error| CommandError::Internal(error.to_string()))??;
    Ok((*definition).clone())
}

/// Put one fixture at a hand-chosen address, and pin it there. One with an
/// address for each DMX break needs `dmx_break`, and only that one moves.
///
/// Refuses a collision or a footprint past 512 with the conflict named; it
/// does not truncate.
pub async fn set_fixture_address(
    services: &AppServices,
    venue_id: String,
    id: String,
    universe: i64,
    address: i64,
    dmx_break: Option<u32>,
) -> Result<(), CommandError> {
    let mut access = fixture_write(services, &venue_id, &id).await?;
    let (universe, address) = (Some(narrow(universe)?), Some(narrow(address)?));
    patch_service::edit_address(&mut access, &id, dmx_break, universe, address).await?;
    commit_and_publish(services, access).await
}

pub async fn auto_patch(
    services: &AppServices,
    venue_id: String,
) -> Result<AutoPatchReport, CommandError> {
    let mut access =
        VenueAccess::<Write>::write(&services.db.0, VenueResource::Venue(&venue_id)).await?;
    let report = patch_service::auto_patch(&mut access, &services.resources_root).await?;
    commit_and_publish(services, access).await?;
    Ok(report)
}

/// One universe as 512 cells — the single source for a footprint strip.
pub async fn universe_occupancy(
    services: &AppServices,
    venue_id: String,
    universe: i64,
) -> Result<Vec<UniverseCell>, CommandError> {
    let mut access =
        VenueAccess::<Read>::read(&services.db.0, VenueResource::Venue(&venue_id)).await?;
    Ok(patch_service::universe_occupancy(&mut access, narrow(universe)?).await?)
}

pub async fn universes_in_use(
    services: &AppServices,
    venue_id: String,
) -> Result<Vec<u16>, CommandError> {
    let mut access =
        VenueAccess::<Read>::read(&services.db.0, VenueResource::Venue(&venue_id)).await?;
    Ok(patch_service::universes_in_use(&mut access).await?)
}

/// Repatch one fixture into another of its definition's modes.
///
/// `allow_move` off is the page's first ask: a mode whose width no longer fits
/// where the fixture stands comes back refused, naming the conflict, and
/// nothing is written. On is the answer to the question that refusal asked,
/// and the returned row says where the allocator put it.
pub async fn set_fixture_mode(
    services: &AppServices,
    venue_id: String,
    id: String,
    mode_name: String,
    allow_move: bool,
) -> Result<PatchedFixture, CommandError> {
    let mut access = fixture_write(services, &venue_id, &id).await?;
    let fixture = patch_service::set_mode(
        &mut access,
        &services.resources_root,
        &id,
        &mode_name,
        allow_move,
    )
    .await?;
    commit_and_publish(services, access).await?;
    Ok(fixture)
}

pub async fn set_address_pinned(
    services: &AppServices,
    venue_id: String,
    id: String,
    pinned: bool,
) -> Result<(), CommandError> {
    let mut access = fixture_write(services, &venue_id, &id).await?;
    patch_service::set_pinned(&mut access, &id, pinned).await?;
    commit_and_publish(services, access).await
}

/// Take fixtures out of the patch and the room, with whatever hangs on them,
/// in one write.
pub async fn remove_patched_fixtures(
    services: &AppServices,
    venue_id: String,
    ids: Vec<String>,
) -> Result<(), CommandError> {
    let venue = VenueResource::Venue(&venue_id);
    let mut access = VenueAccess::<Write>::write(&services.db.0, venue).await?;
    fixture_create::delete(&mut access, &ids).await?;
    commit_and_publish(services, access).await
}

pub async fn rename_patched_fixture(
    services: &AppServices,
    venue_id: String,
    id: String,
    label: String,
) -> Result<(), CommandError> {
    let mut access = fixture_write(services, &venue_id, &id).await?;
    require_changed(fixtures_db::update_fixture_label(&mut access, &id, &label).await?)?;
    commit_and_publish(services, access).await
}

/// Open a write scope on one fixture. `venue_id` is a redundant cross-check —
/// the authorized resource is the fixture itself.
async fn fixture_write<'a>(
    services: &'a AppServices,
    venue_id: &str,
    id: &str,
) -> Result<VenueAccess<'a, Write>, CommandError> {
    let access = VenueAccess::<Write>::write(&services.db.0, VenueResource::Fixture(id)).await?;
    access.require_venue(venue_id)?;
    Ok(access)
}

/// Commit a patch-mutating write and republish the resulting patch.
///
/// Every fixture mutation ends this way, so the read-back, the commit, the
/// DMX output push and the cache invalidation stay in one place and cannot drift
/// apart per command.
async fn commit_and_publish(
    services: &AppServices,
    mut access: VenueAccess<'_, Write>,
) -> Result<(), CommandError> {
    let patch = fixtures_db::get_patched_fixtures(&mut access).await?;
    access.commit().await?;
    publish_patch(services, patch);
    rig_changed();
    Ok(())
}

/// Publish patch changes when the desktop has enabled physical output.
/// Headless hosts retain database edits without opening a socket.
fn publish_patch(services: &AppServices, patch: Vec<PatchedFixture>) {
    if let Some(output) = services.output.as_ref() {
        output.update_patch(patch);
    }
}

/// The wire carries `i64` because that is what a JSON number decodes to; DMX
/// counts are `u16`. Narrowing is a refusal, not a clamp — a negative universe
/// is a caller bug, and truncating it would invent a valid one.
fn narrow(value: i64) -> Result<u16, CommandError> {
    u16::try_from(value)
        .map_err(|_| CommandError::Invalid(format!("{value} is not a DMX universe or address")))
}

/// A write that touched no row means the resource was not in scope.
pub(super) fn require_changed(rows_affected: u64) -> Result<(), CommandError> {
    if rows_affected == 1 {
        Ok(())
    } else {
        Err(CommandError::NotFound("Venue resource not found".into()))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use crate::database::local::auth;
    use crate::dispatch::{dispatch, AppServices};
    use crate::error::CommandError;
    use crate::fixtures::imported;

    async fn venue(services: &AppServices, name: &str) -> String {
        let args = json!({ "name": name, "description": null });
        let venue = dispatch(services, "create_venue", &args).await.unwrap();
        venue["id"].as_str().unwrap().to_string()
    }

    async fn search(services: &AppServices, venue: &str) -> Vec<Value> {
        let args = json!({ "query": "probe", "offset": 0, "limit": 10, "venueId": venue });
        let found = dispatch(services, "search_fixtures", &args).await.unwrap();
        found.as_array().unwrap().clone()
    }

    async fn patch(
        services: &AppServices,
        venue: &str,
        path: &str,
        mode: &str,
    ) -> Result<Value, CommandError> {
        let args = json!({
            "venueId": venue, "hostNodeId": null, "hostSocket": "floor",
            "fixturePath": path, "modeName": mode, "count": 2,
            "layout": { "kind": "even" }, "labelPrefix": null,
        });
        dispatch(services, "distribute", &args).await
    }

    async fn patched(services: &AppServices, venue: &str) -> Vec<Value> {
        let args = json!({ "venueId": venue });
        let rows = dispatch(services, "get_patched_fixtures", &args).await;
        rows.unwrap().as_array().unwrap().clone()
    }

    #[tokio::test]
    async fn the_live_stage_resolves_split_lights_without_offering_them_for_placement() {
        use crate::fixtures::gdtf::tests::breaks::wide_file;
        use crate::sync::triggers::Attribution;

        let directory = tempfile::tempdir().unwrap();
        let resources = crate::resources::source_resources_root().unwrap();
        let services = crate::test_support::signed_in(directory.path(), resources).await;
        let room = venue(&services, "Room").await;
        let file = services
            .venue_files()
            .import(
                &room,
                "panel.gdtf",
                imported::MEDIA_TYPE,
                std::io::Cursor::new(wide_file()),
                Attribution::PERSON,
            )
            .await
            .unwrap();
        let path = imported::fixture_path(&room, &file.hash, "Wide");
        let definition = dispatch(&services, "get_fixture_definition", &json!({"path": path}))
            .await
            .unwrap();
        assert_eq!(definition["modes"][0]["heads"].as_array().unwrap().len(), 3);
        assert!(patch(&services, &room, &path, "Wide").await.is_err());
        assert!(patched(&services, &room).await.is_empty());
    }

    #[tokio::test]
    async fn placing_and_copying_a_zero_channel_gdtf_keeps_old_readers_compatible() {
        let directory = tempfile::tempdir().unwrap();
        let resources = crate::resources::source_resources_root().unwrap();
        let services = crate::test_support::signed_in(directory.path(), resources.clone()).await;
        let room = venue(&services, "Room").await;
        let xml = br#"<GDTF DataVersion="1.2"><FixtureType Name="Lamp" Manufacturer="Synthetic">
<Geometries><Geometry Name="Base"><Beam Name="Beam"/></Geometry></Geometries>
<DMXModes><DMXMode Name="Mains" Geometry="Base"><DMXChannels/></DMXMode></DMXModes>
</FixtureType></GDTF>"#;
        let source = directory.path().join("lamp.gdtf");
        std::fs::write(
            &source,
            crate::mvr_import::tests::archive(&[("description.xml", xml)]),
        )
        .unwrap();
        let imported = dispatch(
            &services,
            "import_gdtf",
            &json!({"venueId": room, "path": source}),
        )
        .await
        .unwrap();
        let path = imported["added"][0]["path"].as_str().unwrap();
        patch(&services, &room, path, "Mains").await.unwrap();
        let stage = crate::services::stage_ops::Stage::new(&services.db.0, &resources, &room);
        let graph = stage.rows().await.unwrap().to_graph().unwrap();
        let rows = patched(&services, &room).await;
        assert_eq!(rows.len(), 2);
        stage
            .duplicate(rows[0]["id"].as_str().unwrap(), graph.root(), "rig", false)
            .await
            .unwrap();
        let rows = patched(&services, &room).await;
        assert_eq!(rows.len(), 3);
        for row in rows {
            assert_eq!(row["numChannels"], 0);
            assert_eq!(row["universe"], 1);
            assert_eq!(row["address"], 1);
        }
    }

    #[tokio::test]
    async fn an_imported_fixture_is_found_and_patched_in_its_venue_alone() {
        let directory = tempfile::tempdir().unwrap();
        let resources = crate::resources::source_resources_root().expect("the shipped bundle");
        let services = crate::test_support::signed_in(directory.path(), resources).await;
        let (room, attic) = (
            venue(&services, "Room").await,
            venue(&services, "Attic").await,
        );
        let file = imported::test_file("Probe", &[("Small", 1), ("Big/2", 3), ("Empty", 0)]);
        let source = directory.path().join("probe.gdtf");
        std::fs::write(&source, &file).unwrap();

        let args = json!({ "venueId": room, "path": source });
        let imported = dispatch(&services, "import_gdtf", &args).await.unwrap();
        let added = &imported["added"];
        assert_eq!(&json!(search(&services, &room).await), added);
        let models: Vec<&str> = added
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["model"].as_str().unwrap())
            .collect();
        assert_eq!(models, ["Probe (Big/2)", "Probe (Small)"]);
        let skipped = imported["skipped"].as_array().unwrap();
        assert_eq!(skipped.len(), 1, "{skipped:?}");
        assert_eq!(skipped[0]["name"], "Empty");
        let reason = skipped[0]["reason"].as_str().unwrap();
        assert!(
            reason.contains("Missing") && !reason.contains("Empty"),
            "{reason}"
        );
        assert!(search(&services, &attic).await.is_empty());

        let kept = services.venue_files().list(&room).await.unwrap();
        let crate::sync::venue_files::Availability::Local(kept) = &kept[0].availability else {
            panic!("{kept:?}");
        };
        assert_eq!(std::fs::read(kept).unwrap(), file);

        let path = added[0]["path"].as_str().unwrap();
        let definition = dispatch(
            &services,
            "get_fixture_definition",
            &json!({ "path": path }),
        )
        .await
        .unwrap();
        assert_eq!(definition["model"], "Probe", "{definition}");

        patch(&services, &room, path, "Big/2").await.unwrap();
        let rows = patched(&services, &room).await;
        assert_eq!(rows.len(), 2);
        for row in &rows {
            assert_eq!(row["fixturePath"], path);
            assert_eq!(row["numChannels"], 3);
        }

        let error = patch(&services, &attic, path, "Big/2").await.unwrap_err();
        assert!(
            error.to_string().contains("not a fixture this venue"),
            "{error}"
        );
        assert!(patched(&services, &attic).await.is_empty());

        // A row another member's device wrote, naming a file of another venue.
        sqlx::query(
            "INSERT INTO fixtures (id, uid, venue_id, universe, address, num_channels,
                 manufacturer, model, mode_name, fixture_path)
             VALUES ('theirs', ?, ?, 1, 1, 3, 'Synthetic', 'Probe', 'Big/2', ?)",
        )
        .bind(crate::test_support::TEST_OWNER)
        .bind(&attic)
        .bind(path)
        .execute(&services.db.0)
        .await
        .unwrap();
        assert_eq!(patched(&services, &attic).await[0]["fixturePath"], "");

        // Another account on this device, with the definition already read.
        auth::arm_write_admission_for_identity_switch(&services.db.0, Some("someone-else"))
            .await
            .unwrap();
        let asked = dispatch(
            &services,
            "get_fixture_definition",
            &json!({ "path": path }),
        )
        .await;
        assert!(asked.is_err(), "{asked:?}");
        let args = json!({ "query": "", "offset": 0, "limit": 1, "venueId": room });
        assert!(dispatch(&services, "search_fixtures", &args).await.is_err());
    }

    #[tokio::test]
    async fn an_address_edit_moves_the_dmx_break_it_names() {
        let directory = tempfile::tempdir().unwrap();
        let resources = crate::resources::source_resources_root().unwrap();
        let services = crate::test_support::signed_in(directory.path(), resources).await;
        let room = venue(&services, "Room").await;
        let source = directory.path().join("probe.gdtf");
        std::fs::write(&source, imported::test_file("Probe", &[("Wide", 3)])).unwrap();
        let args = json!({ "venueId": room, "path": source });
        let imported = dispatch(&services, "import_gdtf", &args).await.unwrap();
        let path = imported["added"][0]["path"].as_str().unwrap();
        patch(&services, &room, path, "Wide").await.unwrap();
        let rows = patched(&services, &room).await;
        let [split, whole] = [0, 1].map(|i| rows[i]["id"].as_str().unwrap().to_owned());
        sqlx::query(
            "UPDATE fixtures SET universe = NULL, address = NULL,
                 dmx_blocks = '[[0,5,1,1],[2,6,1,2]]' WHERE id = ?",
        )
        .bind(&split)
        .execute(&services.db.0)
        .await
        .unwrap();

        let edit = async |id: &str, dmx_break: Option<u32>, universe: i64, address: i64| {
            let args = json!({
                "venueId": room, "id": id, "universe": universe, "address": address,
                "dmxBreak": dmx_break,
            });
            dispatch(&services, "set_fixture_address", &args).await
        };
        let row = async |id: &str| {
            let rows = patched(&services, &room).await;
            rows.into_iter().find(|row| row["id"] == *id).unwrap()
        };

        edit(&split, Some(2), 7, 40).await.unwrap();
        let moved = row(&split).await;
        assert_eq!(moved["dmxBlocks"], "[[0,5,1,1],[2,7,40,2]]");
        assert_eq!(moved["addressPinned"], true);

        // No break, one it has not got, and the channels of its other one.
        for (dmx_break, address) in [(None, 100), (Some(1), 100), (Some(0), 41)] {
            let refused = edit(&split, dmx_break, 7, address).await;
            assert!(
                matches!(refused, Err(CommandError::Invalid(_))),
                "{refused:?}"
            );
        }
        assert_eq!(row(&split).await, moved);

        // The one address of an ordinary light is its break 0.
        for (dmx_break, address) in [(None, 20), (Some(0), 30)] {
            edit(&whole, dmx_break, 3, address).await.unwrap();
            let row = row(&whole).await;
            assert_eq!(
                (&row["universe"], &row["address"]),
                (&json!(3), &json!(address))
            );
            assert_eq!(row.get("dmxBlocks"), None);
        }
    }

    #[tokio::test]
    async fn a_file_luma_cannot_drive_is_not_kept() {
        let directory = tempfile::tempdir().unwrap();
        let resources = crate::resources::source_resources_root().expect("the shipped bundle");
        let services = crate::test_support::signed_in(directory.path(), resources).await;
        let room = venue(&services, "Room").await;
        let source = directory.path().join("probe.gdtf");
        for file in [
            b"not a zip".to_vec(),
            imported::test_file("Probe", &[("Empty", 0)]),
        ] {
            std::fs::write(&source, file).unwrap();
            let args = json!({ "venueId": room, "path": source });
            let refused = dispatch(&services, "import_gdtf", &args).await;
            assert!(
                matches!(refused, Err(CommandError::Invalid(_))),
                "{refused:?}"
            );
        }
        std::fs::File::create(&source)
            .unwrap()
            .set_len(crate::sync::venue_files::MAX_FILE_BYTES + 1)
            .unwrap();
        assert!(crate::sync::venue_files::read_file(&source).is_err());
        assert!(crate::sync::venue_files::read_file(directory.path()).is_err());
        assert!(services.venue_files().list(&room).await.unwrap().is_empty());
    }
}
