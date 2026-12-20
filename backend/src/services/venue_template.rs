//! A venue written out as a [`VenueTemplate`] and a new venue made from one.
//!
//! [`of`] reads a venue into a template; [`create`] makes a venue from one,
//! in the transaction that creates the venue, so it exists whole or not at
//! all. [`demo`] is the template shipped in the binary: the venue a new
//! account can start from instead of an empty room.

use std::collections::HashMap;

use sqlx::SqlitePool;
use uuid::Uuid;

use crate::database::local::venue_access::AuthorizedVenue;
use crate::database::local::{
    fixtures as fixtures_db, groups as groups_db, venue_graph as venue_graph_db,
    venues as venues_db,
};
use crate::models::venue_graph::VenueTemplate;
use crate::models::venues::Venue;
use crate::services::stage_ops::{self, StageError};
use crate::venue_graph;

/// The venue a new account can start from. Written by [`of`] from a venue
/// built in the app. To refresh it, run `export_venue_template` through
/// `luma-cli rpc` on a copy of the library and save its `ok`, renamed, as
/// `resources/venues/main-stage.json`.
pub fn demo() -> Result<VenueTemplate, String> {
    serde_json::from_str(include_str!("../../../resources/venues/main-stage.json"))
        .map_err(|error| format!("the demo venue does not read: {error}"))
}

/// The venue as a template, under ids counted from 1 in the order the rows
/// are read, so the same venue writes the same document.
pub async fn of(access: &mut impl AuthorizedVenue) -> Result<VenueTemplate, String> {
    let venue = venues_db::get_venue(access).await?;
    let template = VenueTemplate {
        name: venue.name,
        environment: venue.environment,
        haze: venue.haze,
        groups: groups_db::list_groups(access).await?,
        rows: venue_graph_db::get_graph(access).await?,
        patch: fixtures_db::get_patched_fixtures(access).await?,
    };
    let mut count = 0;
    Ok(renamed(template, "", |_| {
        count += 1;
        count.to_string()
    }))
}

/// A new venue of the signed-in account's holding everything in `template`,
/// under ids of its own.
pub async fn create(pool: &SqlitePool, template: VenueTemplate) -> Result<Venue, StageError> {
    let template_root = template
        .rows
        .nodes
        .iter()
        .find(|node| node.placement.is_none())
        .map(|node| node.id.clone())
        .ok_or_else(|| StageError::Refused("the template has no venue root".into()))?;
    let mut access = venues_db::begin_venue(pool, &template.name, None).await?;
    let root = venue_graph_db::root_id(&mut access)
        .await?
        .ok_or_else(|| StageError::Internal("the new venue has no root".into()))?;
    let venue_id = access.venue_id().to_owned();
    // The new venue's root is the template's: everything else hangs off it.
    let template = renamed(template, &venue_id, |id| {
        if id == template_root {
            root.clone()
        } else {
            Uuid::new_v4().to_string()
        }
    });

    venues_db::set_environment(&mut access, template.environment).await?;
    venues_db::set_haze(&mut access, template.haze).await?;
    // Groups before lights: a light arrives with its memberships.
    for group in &template.groups {
        groups_db::insert_group_row(&mut access, group).await?;
    }
    stage_ops::restore_rows(&mut access, &template.rows, &template.patch).await?;
    let venue = venues_db::get_venue(&mut access).await?;
    venue_graph::commit_graph(access).await?;
    Ok(venue)
}

/// The same venue with every id put through `rename` (asked once per id) and
/// every row made `venue_id`'s and nobody's.
fn renamed(
    mut template: VenueTemplate,
    venue_id: &str,
    mut rename: impl FnMut(&str) -> String,
) -> VenueTemplate {
    let mut names: HashMap<String, String> = HashMap::new();
    let mut id = |old: &mut String| {
        let new = match names.get(old.as_str()) {
            Some(new) => new.clone(),
            None => {
                let new = rename(old);
                names.insert(old.clone(), new.clone());
                new
            }
        };
        *old = new;
    };

    for node in &mut template.rows.nodes {
        id(&mut node.id);
        node.venue_id = venue_id.to_owned();
        if let Some(placement) = &mut node.placement {
            id(&mut placement.parent);
        }
        if let Some(focus) = &mut node.focus {
            id(focus);
        }
    }
    template.rows.params = std::mem::take(&mut template.rows.params)
        .into_iter()
        .map(|(mut node, params)| {
            id(&mut node);
            (node, params)
        })
        .collect();
    for constraint in &mut template.rows.constraints {
        id(&mut constraint.node_id);
        id(&mut constraint.target_node);
    }
    for group in &mut template.groups {
        id(&mut group.id);
        group.venue_id = venue_id.to_owned();
        group.uid = None;
        group.created_at.clear();
        group.updated_at.clear();
    }
    for row in &mut template.patch {
        id(&mut row.id);
        if let Some(parent) = &mut row.multipatch_of {
            id(parent);
        }
        row.venue_id = venue_id.to_owned();
        row.uid = None;
    }
    for membership in &mut template.rows.memberships {
        id(&mut membership.id);
        id(&mut membership.fixture_id);
        id(&mut membership.group_id);
    }
    template
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::local::venue_access::{Read, VenueAccess, VenueResource};
    use crate::dispatch::AppServices;

    async fn library() -> (tempfile::TempDir, AppServices) {
        let directory = tempfile::tempdir().unwrap();
        let resources_root = crate::resources::source_resources_root().expect("the shipped bundle");
        let services = crate::test_support::signed_in(directory.path(), resources_root).await;
        (directory, services)
    }

    async fn read_back(services: &AppServices, venue: &Venue) -> VenueTemplate {
        let mut access = VenueAccess::<Read>::read(&services.db.0, VenueResource::Venue(&venue.id))
            .await
            .unwrap();
        of(&mut access).await.unwrap()
    }

    /// What a template holds, with every id replaced by what it names, so two
    /// templates of the same venue under different ids compare equal.
    fn contents(template: &VenueTemplate) -> Vec<String> {
        let rows = &template.rows;
        let node = |id: &str| {
            let node = rows.nodes.iter().find(|node| node.id == id).unwrap();
            let patch = template.patch.iter().find(|row| row.id == id);
            format!(
                "{} {:?} {:?} {:?}",
                node.kind,
                node.catalog_ref,
                node.label,
                patch.map(|row| (&row.patch, &row.mode_name, row.num_channels)),
            )
        };
        let group = |id: &str| {
            let group = template.groups.iter().find(|group| group.id == id).unwrap();
            format!("{:?} #{}", group.name, group.display_order)
        };
        let mut lines = vec![format!(
            "venue {} {:?} {:?}",
            template.name, template.environment, template.haze
        )];
        for row in &rows.nodes {
            lines.push(format!(
                "node {} on {:?} {:?}",
                node(&row.id),
                row.placement
                    .as_ref()
                    .map(|placement| (node(&placement.parent), &placement.attachment)),
                rows.params.get(&row.id),
            ));
        }
        for constraint in &rows.constraints {
            lines.push(format!(
                "constraint {} {} -> {} {}",
                node(&constraint.node_id),
                constraint.my_socket,
                node(&constraint.target_node),
                constraint.target_socket
            ));
        }
        for row in &template.patch {
            lines.push(format!(
                "light {} {:?} {} {} with {:?}",
                node(&row.id),
                row.fixture_number,
                row.invert_pan,
                row.invert_tilt,
                row.multipatch_of.as_deref().map(node),
            ));
        }
        for row in &template.groups {
            lines.push(format!(
                "group {} {:?} {:?} {:?} {:?}",
                group(&row.id),
                row.axis_lr,
                row.axis_fb,
                row.axis_ab,
                row.movement_config.is_some()
            ));
        }
        for member in &rows.memberships {
            lines.push(format!(
                "member {} in {} head {} #{}",
                node(&member.fixture_id),
                group(&member.group_id),
                member.head_index,
                member.display_order
            ));
        }
        lines.sort();
        lines
    }

    #[tokio::test]
    async fn the_demo_venue_is_made_whole_and_is_its_makers_own() {
        let (_directory, services) = library().await;
        let demo = demo().unwrap();
        assert!(!demo.patch.is_empty() && !demo.groups.is_empty());

        let venue = create(&services.db.0, demo.clone()).await.unwrap();
        assert!(venue.capability.manage, "the maker owns the venue");
        assert_eq!(
            contents(&read_back(&services, &venue).await),
            contents(&demo)
        );

        // A second one shares nothing with the first: neither a row nor an id.
        let again = create(&services.db.0, demo.clone()).await.unwrap();
        assert_ne!(again.id, venue.id);
        assert_eq!(
            contents(&read_back(&services, &again).await),
            contents(&demo)
        );
        assert_eq!(
            contents(&read_back(&services, &venue).await),
            contents(&demo)
        );
    }

    /// The demo is only a demo if the app that ships it can draw and drive
    /// every light in it.
    #[tokio::test]
    async fn every_light_in_the_demo_venue_is_in_the_shipped_library() {
        let root = crate::resources::source_resources_root().expect("the shipped bundle");
        for row in demo().unwrap().patch {
            let definition = crate::fixtures::definition(&root, &row.fixture_path)
                .unwrap_or_else(|error| panic!("{}: {error}", row.fixture_path));
            let mode = definition
                .modes
                .iter()
                .find(|mode| mode.name == row.mode_name)
                .unwrap_or_else(|| panic!("{} has no mode {}", row.fixture_path, row.mode_name));
            assert_eq!(
                mode.channels.len() as i64,
                row.num_channels,
                "{} {}",
                row.fixture_path,
                row.mode_name
            );
        }
    }

    #[tokio::test]
    async fn a_template_that_does_not_fit_leaves_no_venue_behind() {
        let (_directory, services) = library().await;
        let mut template = demo().unwrap();
        // Two lights on one address: the second is refused.
        let taken = template
            .patch
            .iter()
            .find(|row| row.num_channels > 0)
            .map(|row| row.patch.clone())
            .unwrap();
        let other = template
            .patch
            .iter_mut()
            .filter(|row| row.num_channels > 0)
            .nth(1)
            .unwrap();
        other.patch = taken;

        create(&services.db.0, template).await.unwrap_err();
        let venues = venues_db::list_venues(&services.db.0).await.unwrap();
        assert!(venues.is_empty(), "a venue was left half made: {venues:?}");
    }

    #[tokio::test]
    async fn a_venue_written_out_and_made_again_is_the_same_venue() {
        let (_directory, services) = library().await;
        let first = create(&services.db.0, demo().unwrap()).await.unwrap();
        let light = "(SELECT min(id) FROM fixtures WHERE num_channels > 1)";
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE fixtures SET fixture_number = 'A012', invert_tilt = 1, address_pinned = 0,
                 universe = NULL, address = NULL, dmx_blocks = '[[0,60,1,1],[1,61,1,1]]',
                 multipatch_of = (SELECT max(id) FROM fixtures)
             WHERE id = {light}"
        )))
        .execute(&services.db.0)
        .await
        .unwrap();
        let written = read_back(&services, &first).await;
        // What is written names no account and no venue.
        let text = serde_json::to_string(&written).unwrap();
        assert!(!text.contains(&first.id));
        assert!(first.uid.as_deref().is_some_and(|uid| !text.contains(uid)));

        let second = create(&services.db.0, written.clone()).await.unwrap();
        assert_eq!(
            contents(&read_back(&services, &second).await),
            contents(&written)
        );
    }
}
