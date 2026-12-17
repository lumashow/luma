//! Saving a fixture a venue writes for itself ([`crate::fixtures::custom`]).

use luma_fixture::control::{Attr, Control, SlotRef};
use luma_fixture::{Fixture, JointKind};

use crate::database::local::venue_access::{AuthorizedVenue, VenueAccess, Write};
use crate::database::local::{fixture_specs, fixtures as fixtures_db, venue_graph};
use crate::fixtures::sources::{self, Source};
use crate::fixtures::{custom, library};
use crate::models::fixtures::FixtureDefinition;

/// Add `spec` to the venue `access` is to, in `pool`, as a fixture of its own, or with `replace` (a
/// `custom:<id>` path of this venue) change that fixture. Commits, and
/// returns the fixture's path.
///
/// `kept` are the documents it was written from, and become the spec's
/// `meta.provenance`: that is this function's to write, so a hash in it names
/// a document that was read. A fixture is saved only with a manual among them.
/// A replacement keeps the manual, and the photos, it is not given new ones of.
///
/// A spec is saved only if it builds, has a maker, a model and a mode, and
/// its modes pass [`faults`]. A second fixture with a name the venue
/// already wrote is refused, so a correction is a `replace` and not a
/// duplicate. A replacement that drops or resizes a mode a patched fixture is
/// in is refused: the patch would address channels the fixture no longer has.
///
/// # Errors
/// The spec is refused for one of those reasons, or the write failed.
pub async fn save(
    pool: &sqlx::SqlitePool,
    mut access: VenueAccess<'_, Write>,
    spec: &serde_json::Value,
    replace: Option<&str>,
    kept: &[Source],
) -> Result<String, String> {
    let mut spec = spec.clone();
    let mut listed: Vec<serde_json::Value> = kept.iter().map(Source::json).collect();
    // A correction is read from what the fixture already cites.
    let held = replace
        .and_then(custom::spec)
        .and_then(|held| serde_json::from_str::<serde_json::Value>(&held).ok());
    for source in held
        .iter()
        .filter_map(|held| held["meta"]["provenance"]["sources"].as_array())
        .flatten()
    {
        let manual = source["kind"] != "photo";
        if !kept.iter().any(|new| new.is_manual() == manual) {
            listed.push(source.clone());
        }
    }
    let listed = serde_json::Value::Array(listed);
    if !sources::names_a_manual(Some(&listed)) {
        return Err("A fixture is saved with the manual it was written from: \
                    open it with `manual(address)` and pass it as `manual=`"
            .into());
    }
    if !spec["meta"].is_object() {
        return Err("The spec has no `meta`".into());
    }
    // Whole, not merged: a spec started from a library fixture carries what
    // was checked about that one.
    spec["meta"]["provenance"] = serde_json::json!({ "sources": listed });
    let text = spec.to_string();
    let control = Control::from_value(&spec["control"])
        .map_err(|error| format!("`control` is not a control section: {error}"))?;
    if text.len() > custom::MAX_SPEC_BYTES {
        return Err(format!(
            "The spec is {} KB; a fixture spec is at most {} KB",
            text.len() / 1024,
            custom::MAX_SPEC_BYTES / 1024
        ));
    }
    let definition = library::parse(&text)?;
    if definition.manufacturer.trim().is_empty() || definition.model.trim().is_empty() {
        return Err("The spec needs `meta.manufacturer` and `meta.model`".into());
    }
    if definition.modes.is_empty() {
        return Err("The spec has no mode: `control.modes` lists what can be patched".into());
    }
    if let Some(fault) = faults(&control, &definition).into_iter().next() {
        return Err(fault);
    }

    let replaced = match replace {
        Some(path) => Some(
            custom::id(path)
                .ok_or_else(|| format!("`{path}` is not a fixture this venue wrote"))?
                .to_owned(),
        ),
        None => None,
    };
    let name =
        |maker: &str, model: &str| (maker.trim().to_lowercase(), model.trim().to_lowercase());
    let wanted = name(&definition.manufacturer, &definition.model);
    for (id, held) in fixture_specs::list(&mut access).await? {
        if replaced.as_deref() == Some(id.as_str()) {
            continue;
        }
        let Ok(other) = Fixture::from_json(&held) else {
            continue;
        };
        let meta = &other.meta;
        let taken = name(
            meta.manufacturer.as_deref().unwrap_or_default(),
            meta.model.as_deref().unwrap_or(&meta.id),
        );
        if taken == wanted {
            return Err(format!(
                "This venue already wrote {} {} as `{}`; pass it as `replace` to change it",
                definition.manufacturer,
                definition.model,
                custom::fixture_path(&id)
            ));
        }
    }

    if let Some(path) = replace {
        for patched in fixtures_db::get_patched_fixtures(&mut access).await? {
            if patched.fixture_path != path {
                continue;
            }
            let width = definition
                .modes
                .iter()
                .find(|mode| mode.name == patched.mode_name)
                .map(|mode| mode.channels.len());
            if width != usize::try_from(patched.num_channels).ok() {
                return Err(format!(
                    "`{}` is patched in mode `{}` with {} channels, which the new spec {}",
                    patched.label.as_deref().unwrap_or(&patched.id),
                    patched.mode_name,
                    patched.num_channels,
                    match width {
                        Some(width) => format!("gives {width}"),
                        None => "no longer has".to_owned(),
                    }
                ));
            }
        }
        sqlx::query(
            "UPDATE fixtures SET manufacturer = ?, model = ?
             WHERE venue_id = ? AND fixture_path = ? AND (manufacturer <> ? OR model <> ?)",
        )
        .bind(&definition.manufacturer)
        .bind(&definition.model)
        .bind(access.venue_id().to_owned())
        .bind(path)
        .bind(&definition.manufacturer)
        .bind(&definition.model)
        .execute(&mut *access.connection())
        .await
        .map_err(|error| format!("Failed to rename the patched fixtures: {error}"))?;
    }

    let id = fixture_specs::save(&mut access, replaced.as_deref(), &text).await?;
    access.commit().await?;
    custom::read(pool).await?;
    venue_graph::rig_changed();
    Ok(custom::fixture_path(&id))
}

/// What is wrong with a spec that builds, said the way its writer needs it:
/// each of these sends a light the wrong DMX, and the library's own gate
/// refuses them before a spec ships. A saved spec has had no gate but this.
fn faults(control: &Control, definition: &FixtureDefinition) -> Vec<String> {
    let mut faults = Vec::new();
    let Some(source) = definition.library.as_ref() else {
        return faults;
    };
    let cells = source.built.cells.len().max(1);
    let joint = |kind| luma_scene::library::own_joint(&source.built, kind).is_some();
    let mut names = std::collections::BTreeSet::new();
    for mode in &control.modes {
        if mode.name.trim().is_empty() || !names.insert(&mode.name) {
            faults.push(format!(
                "Mode names are unique and not empty; `{}` is neither",
                mode.name
            ));
        }
        let resolved = match control.resolve(&mode.name) {
            Ok(resolved) => resolved,
            Err(error) => {
                faults.push(error.to_string());
                continue;
            }
        };
        for param in &resolved.params {
            let at = format!(
                "Mode `{}`, channel {} ({})",
                mode.name,
                param.bytes[0] + 1,
                param.attr.path()
            );
            if let Some(cell) = param.cell.map(|cell| cell.span()[1] as usize) {
                if cell >= cells {
                    faults.push(format!(
                        "{at} is for cell {cell}, and the fixture's face has {cells}: cells count from 0"
                    ));
                }
            }
            let moved = match param.attr {
                Attr::Pan => Some((JointKind::Pan, "pan")),
                Attr::Tilt => Some((JointKind::Tilt, "tilt")),
                _ => None,
            };
            if let Some((_, name)) = moved.filter(|(kind, _)| !joint(*kind)) {
                faults.push(format!(
                    "{at} moves a joint the body does not have: give `rig.joints.{name}` \
                     `\"drive\": \"dmx\"` and its range"
                ));
            }
            let mut above = None;
            for range in &param.ranges {
                let [lo, hi] = range.dmx;
                if lo > hi || above.is_some_and(|above| lo <= above) {
                    faults.push(format!(
                        "{at}: its ranges run upward and do not overlap; [{lo}, {hi}] does not fit"
                    ));
                }
                above = Some(hi);
            }
            let Some(wheel) = &param.wheel else {
                continue;
            };
            let Some(slots) = control.wheels.get(wheel) else {
                faults.push(format!(
                    "{at} names wheel `{wheel}`, which `control.wheels` does not have"
                ));
                continue;
            };
            for range in &param.ranges {
                let far = match range.slot {
                    Some(SlotRef::One(slot)) => slot,
                    Some(SlotRef::Two([a, b])) => a.max(b),
                    None => continue,
                };
                if far as usize >= slots.len() {
                    faults.push(format!(
                        "{at} selects slot {far} of `{wheel}`, which has {}: slots count from 0",
                        slots.len()
                    ));
                }
            }
        }
    }
    faults
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::local::venue_access::{Read, VenueResource};
    use crate::dispatch::{dispatch, AppServices};

    const PAR: &str = "chauvet/slimpar-64";

    /// A signed-in library with one venue, over the shipped resources:
    /// placing a fixture reads the stage catalog.
    async fn room() -> (tempfile::TempDir, AppServices, String) {
        let directory = tempfile::tempdir().unwrap();
        let root = crate::resources::source_resources_root().expect("the shipped bundle");
        let services = crate::test_support::signed_in(directory.path(), root).await;
        let venue = dispatch(
            &services,
            "create_venue",
            &serde_json::json!({ "name": "Room", "description": null }),
        )
        .await
        .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned();
        (directory, services, venue)
    }

    /// The library's par under another model name.
    fn par(services: &AppServices, model: &str) -> serde_json::Value {
        let library =
            crate::resources::fixture_library_root(Some(&services.resources_root)).unwrap();
        let mut spec: serde_json::Value =
            serde_json::from_slice(&std::fs::read(library::spec_path(&library, PAR)).unwrap())
                .unwrap();
        spec["meta"]["model"] = model.into();
        spec
    }

    fn manual() -> [Source; 1] {
        [sources::manual_for_tests()]
    }

    async fn write<'a>(services: &'a AppServices, venue: &str) -> VenueAccess<'a, Write> {
        VenueAccess::<Write>::write(&services.db.0, VenueResource::Venue(venue))
            .await
            .unwrap()
    }

    async fn saved(services: &AppServices, venue: &str) -> usize {
        let mut access = VenueAccess::<Read>::read(&services.db.0, VenueResource::Venue(venue))
            .await
            .unwrap();
        fixture_specs::list(&mut access).await.unwrap().len()
    }

    #[tokio::test]
    async fn a_saved_spec_is_a_fixture_the_venue_finds_and_resolves() {
        let (_directory, services, venue) = room().await;
        let spec = par(&services, "Own Par");
        let path = save(
            &services.db.0,
            write(&services, &venue).await,
            &spec,
            None,
            &manual(),
        )
        .await
        .unwrap();

        let root = &services.resources_root;
        assert_eq!(
            crate::fixtures::definition(root, &path).unwrap().model,
            "Own Par"
        );
        let found = crate::services::fixtures::library(root, Some(&venue), "own par", 5).unwrap();
        assert_eq!(found.first().map(|found| found.path.as_str()), Some(&*path));
        let elsewhere = crate::services::fixtures::library(root, None, "own par", 5).unwrap();
        assert!(elsewhere.iter().all(|found| found.path != path));
        assert_eq!(saved(&services, &venue).await, 1);
    }

    /// A collaborator's removal arrives as a missing row.
    #[tokio::test]
    async fn a_fixture_whose_row_is_gone_is_no_longer_one() {
        let (_directory, services, venue) = room().await;
        let spec = par(&services, "Removed");
        let pool = &services.db.0;
        let path = save(pool, write(&services, &venue).await, &spec, None, &manual())
            .await
            .unwrap();
        sqlx::query("DELETE FROM fixture_specs WHERE id = ?")
            .bind(custom::id(&path))
            .execute(pool)
            .await
            .unwrap();
        custom::read(pool).await.unwrap();

        let root = &services.resources_root;
        assert!(crate::fixtures::definition(root, &path).is_err());
        let found = crate::services::fixtures::library(root, Some(&venue), "removed", 5).unwrap();
        assert!(found.iter().all(|found| found.path != path));
        // Nor can it be corrected back into being.
        let again = save(
            pool,
            write(&services, &venue).await,
            &spec,
            Some(&path),
            &manual(),
        )
        .await;
        assert!(again.is_err());
        assert!(crate::fixtures::definition(root, &path).is_err());
    }

    #[tokio::test]
    async fn a_name_the_venue_wrote_is_changed_by_replacing_it() {
        let (_directory, services, venue) = room().await;
        let spec = par(&services, "Twice");
        let path = save(
            &services.db.0,
            write(&services, &venue).await,
            &spec,
            None,
            &manual(),
        )
        .await
        .unwrap();
        let again = save(
            &services.db.0,
            write(&services, &venue).await,
            &spec,
            None,
            &manual(),
        )
        .await;
        assert!(again.unwrap_err().contains(&path));

        let mut changed = spec.clone();
        changed["meta"]["manufacturer"] = "Somebody".into();
        // A correction read from the same manual does not have to name it again.
        let replaced = save(
            &services.db.0,
            write(&services, &venue).await,
            &changed,
            Some(&path),
            &[],
        )
        .await
        .unwrap();
        assert_eq!(replaced, path);
        let sources = crate::fixtures::spec(&services.resources_root, &path).unwrap()["meta"]
            ["provenance"]["sources"]
            .clone();
        assert_eq!(sources, serde_json::json!([manual()[0].json()]));
        let definition = crate::fixtures::definition(&services.resources_root, &path).unwrap();
        assert_eq!(definition.manufacturer, "Somebody");
        assert_eq!(saved(&services, &venue).await, 1);
    }

    #[tokio::test]
    async fn a_replacement_loses_only_the_sources_it_is_given_new_ones_of() {
        let (_directory, services, venue) = room().await;
        let spec = par(&services, "Sourced");
        let [manual] = manual();
        let photo = sources::photo_for_tests();
        let both = [manual.clone(), photo.clone()];
        let path = save(
            &services.db.0,
            write(&services, &venue).await,
            &spec,
            None,
            &both,
        )
        .await
        .unwrap();
        for given in [&both[..1], &both[1..], &[]] {
            save(
                &services.db.0,
                write(&services, &venue).await,
                &spec,
                Some(&path),
                given,
            )
            .await
            .unwrap();
            let saved = crate::fixtures::spec(&services.resources_root, &path).unwrap();
            let kept = saved["meta"]["provenance"]["sources"].as_array().unwrap();
            assert_eq!(kept.len(), 2, "{kept:?}");
            assert!(kept.contains(&manual.json()) && kept.contains(&photo.json()));
        }
    }

    #[tokio::test]
    async fn what_does_not_build_is_not_saved() {
        let (_directory, services, venue) = room().await;
        let mut no_modes = par(&services, "Nothing");
        no_modes["control"]["modes"] = serde_json::json!([]);
        for spec in [serde_json::json!({ "format": "luma-fixture/0" }), no_modes] {
            let refused = save(
                &services.db.0,
                write(&services, &venue).await,
                &spec,
                None,
                &manual(),
            )
            .await;
            assert!(refused.is_err(), "{spec}");
        }
        assert_eq!(saved(&services, &venue).await, 0);
    }

    #[tokio::test]
    async fn a_mode_that_would_send_wrong_dmx_is_refused_with_the_channel_named() {
        let (_directory, services, venue) = room().await;
        let mode = |channels: serde_json::Value, footprint: usize| {
            let mut spec = par(&services, "Faulty");
            spec["control"]["modes"] =
                serde_json::json!([{ "name": "m", "footprint": footprint, "channels": channels }]);
            spec
        };
        let wrong = [
            // The par has one cell and no motor.
            (
                mode(serde_json::json!([{ "attr": "colour/red", "cell": 3 }]), 1),
                "cell 3",
            ),
            (
                mode(serde_json::json!([{ "attr": "position/pan" }]), 1),
                "rig.joints.pan",
            ),
            (
                mode(
                    serde_json::json!([{ "attr": "shutter", "ranges": [
                        { "dmx": [0, 100], "state": "closed" },
                        { "dmx": [50, 255], "state": "open" }] }]),
                    1,
                ),
                "overlap",
            ),
            (
                mode(
                    serde_json::json!([{ "attr": "colour/wheel", "wheel": "c" }]),
                    1,
                ),
                "wheel `c`",
            ),
            (
                mode(serde_json::json!([{ "attr": "dimmer" }]), 2),
                "footprint",
            ),
            (
                mode(
                    serde_json::json!([{ "repeat": {
                        "cells": { "from": 0, "to": 4_000_000_000_u32 },
                        "channels": [{ "attr": "dimmer" }] } }]),
                    8,
                ),
                "more than 512 slots",
            ),
        ];
        for (spec, why) in wrong {
            let refused = save(
                &services.db.0,
                write(&services, &venue).await,
                &spec,
                None,
                &manual(),
            )
            .await
            .unwrap_err();
            assert!(refused.contains(why), "{why}: {refused}");
        }
        assert_eq!(saved(&services, &venue).await, 0);
    }

    #[tokio::test]
    async fn a_fixture_is_not_saved_without_its_manual() {
        let (_directory, services, venue) = room().await;
        // What the spec says of its own sources is not a document anyone read.
        let mut spec = par(&services, "Unsourced");
        spec["meta"]["provenance"] = serde_json::json!({ "sources": [manual()[0].json()] });
        let refused = save(
            &services.db.0,
            write(&services, &venue).await,
            &spec,
            None,
            &[],
        )
        .await;
        assert!(refused.unwrap_err().contains("manual"));
        assert_eq!(saved(&services, &venue).await, 0);
    }

    #[tokio::test]
    async fn a_replacement_keeps_the_modes_patched_fixtures_are_in() {
        let (_directory, services, venue) = room().await;
        let spec = par(&services, "Patched");
        let path = save(
            &services.db.0,
            write(&services, &venue).await,
            &spec,
            None,
            &manual(),
        )
        .await
        .unwrap();
        let definition = crate::fixtures::definition(&services.resources_root, &path).unwrap();
        let mode = &definition.modes[0];
        let placed = dispatch(
            &services,
            "distribute",
            &serde_json::json!({
                "venueId": venue, "hostNodeId": null, "hostSocket": null,
                "fixturePath": path, "modeName": mode.name, "count": 2,
                "layout": { "kind": "spacing", "metres": 1.0 }, "labelPrefix": null,
            }),
        )
        .await
        .unwrap();
        assert_eq!(placed["refusal"], serde_json::json!(null), "{placed}");
        assert_eq!(placed["fixtures"].as_array().unwrap().len(), 2);

        let mut without = spec.clone();
        let modes = without["control"]["modes"].as_array_mut().unwrap();
        modes.retain(|kept| kept["name"] != serde_json::json!(mode.name));
        let refused = save(
            &services.db.0,
            write(&services, &venue).await,
            &without,
            Some(&path),
            &[],
        )
        .await;
        assert!(refused.unwrap_err().contains(&mode.name));
        assert_eq!(
            crate::fixtures::definition(&services.resources_root, &path)
                .unwrap()
                .modes
                .len(),
            definition.modes.len()
        );
    }
}
