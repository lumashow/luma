//! A venue made from an MVR file, and the MVR made from the venue again.
//!
//! The archive is kept whole, as a venue file that is never rewritten. Each of
//! its objects is a node of the venue under an id worked out from the venue and
//! the object's UUID, so which node is which object needs no table: the
//! archive's plan says it again, on any device. [`export`] writes the stored
//! places into a copy of the archive, and refuses a venue whose rig differs
//! from the archive in anything but where things stand.
//!
//! Every light is a fixture node with its row, whether or not the file says
//! where DMX reaches it: one with no address, with one that does not fit, or on
//! channels another light has, is a light that is not patched. A light whose
//! GDTF Luma cannot use is one too: its row says what the file called it and
//! names no definition. Every other object is a piece held by its transform.
//! What a piece or such a light looks like is in the archive, so its node's
//! `catalog_ref`, `mvr:<sha256 of the archive>/<object UUID>`, is no catalog
//! piece.
//!
//! The server refuses a transform until the data is at format 8
//! (`supabase/migrations/20261218130000_free_placement.sql`) and a light with no
//! address until it is at format 9
//! (`supabase/migrations/20261219121000_optional_patch.sql`), so nothing a
//! person can reach imports before then.

use std::collections::hash_map::Entry;
use std::collections::HashMap;
use std::io::Cursor;

use glam::DMat4;
use luma_mvr::{Matrix, Mvr};
use luma_scene::venue::{Attachment, Edge, LocalTransform, NodeKind};
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;

use crate::database::local::venue_access::{Read, VenueAccess, VenueResource};
use crate::database::local::{fixtures as fixtures_db, venue_graph as venue_graph_db, venues};
use crate::error::CommandError;
use crate::fixtures::imported;
use crate::models::fixtures::{FixtureDefinition, PatchedFixture};
use crate::models::venue_graph::{VenueGraphRows, VenueNode};
use crate::models::venues::Venue;
use crate::mvr_import::{self, Plan, Warning};
use crate::services::stage_ops;
use crate::sync::venue_files::{FileHash, VenueFiles};
use crate::venue_graph;

/// What a venue file holding an MVR is imported as.
pub const MEDIA_TYPE: &str = "application/x-mvr";

pub struct Imported {
    pub venue: Venue,
    /// What Luma does not do as the file says, by node id.
    pub warnings: Vec<(String, Warning)>,
}

/// A new venue of the signed-in account's holding the rig of `bytes`, with the
/// archive and the GDTF files its lights use. It exists whole or not at all.
pub async fn import(
    pool: &SqlitePool,
    files: &VenueFiles,
    name: &str,
    bytes: Vec<u8>,
) -> Result<Imported, CommandError> {
    let mvr = read(move || Ok(bytes)).await?;
    let plan = mvr_import::plan(&mvr).map_err(CommandError::Invalid)?;
    let archive = files.stage(Cursor::new(mvr.bytes().to_vec())).await?;
    let mut gdtfs = HashMap::new();
    for node in &plan.nodes {
        let (Some(known), Some(spec)) = (known(&plan, node), &node.object.gdtf_spec) else {
            continue;
        };
        if let Entry::Vacant(slot) = gdtfs.entry(known.gdtf) {
            let data = mvr_import::gdtf_file(&mvr, spec).map_err(invalid)?;
            slot.insert((spec, files.stage(Cursor::new(data)).await?));
        }
    }

    let mut access = venues::begin_venue(pool, name, None).await?;
    let venue_id = access.venue_id().to_owned();
    let root = venue_graph_db::root_id(&mut access)
        .await?
        .ok_or_else(|| CommandError::Internal("the new venue has no root".into()))?;
    let rig = Rig::of(&plan, &venue_id, &root, &archive.hash)?;
    let warnings = plan
        .nodes
        .iter()
        .zip(&rig.rows.nodes[1..])
        .flat_map(|(planned, node)| {
            let warnings = planned.warnings.iter().cloned();
            warnings.map(|warning| (node.id.clone(), warning))
        })
        .collect();

    // Files before the rows that name them: that is the order they sync in.
    let file_name = format!("{name}.mvr");
    files
        .add(&mut access, archive, &file_name, MEDIA_TYPE)
        .await?;
    for (spec, staged) in gdtfs.into_values() {
        files
            .add(&mut access, staged, spec, imported::MEDIA_TYPE)
            .await?;
    }
    stage_ops::restore_rows(&mut access, &rig.rows, &rig.patch).await?;
    let venue = venues::get_venue(&mut access).await?;
    venue_graph::commit_graph(access).await?;
    Ok(Imported { venue, warnings })
}

/// The archive the venue was imported from, with its objects where the venue
/// has them now: the archive's own bytes when nothing has moved.
///
/// # Errors
/// The venue was not imported, or its rig has been changed in a way the
/// archive cannot be made to say.
pub async fn export(
    pool: &SqlitePool,
    files: &VenueFiles,
    venue_id: &str,
) -> Result<Vec<u8>, CommandError> {
    let kept = files.list(venue_id).await?;
    let mut archives = kept.iter().filter(|file| file.media_type == MEDIA_TYPE);
    let (Some(source), None) = (archives.next(), archives.next()) else {
        return Err(CommandError::Invalid(
            "This venue was not imported from an MVR file".into(),
        ));
    };
    let path = files.fetch(venue_id, &source.hash).await?;
    let mvr = read(move || std::fs::read(path)).await?;
    let plan = mvr_import::plan(&mvr).map_err(CommandError::Invalid)?;

    let mut access = VenueAccess::<Read>::read(pool, VenueResource::Venue(venue_id)).await?;
    let root = venue_graph_db::root_id(&mut access)
        .await?
        .ok_or_else(|| CommandError::Invalid("This venue has not finished syncing".into()))?;
    let rows = venue_graph_db::get_graph(&mut access).await?;
    let patch = fixtures_db::get_patched_fixtures(&mut access).await?;
    drop(access);

    let moves = Rig::of(&plan, venue_id, &root, &source.hash)?
        .moves(&plan, &rows, &patch)
        .map_err(|what| {
            CommandError::Invalid(format!("MVR export can only keep moves, but {what}"))
        })?;
    Ok(mvr.with_matrices(&moves).map_err(invalid)?.bytes().to_vec())
}

fn invalid(error: luma_mvr::Error) -> CommandError {
    CommandError::Invalid(error.to_string())
}

async fn read(
    bytes: impl FnOnce() -> std::io::Result<Vec<u8>> + Send + 'static,
) -> Result<Mvr, CommandError> {
    tokio::task::spawn_blocking(move || {
        let bytes = bytes().map_err(|error| CommandError::Internal(error.to_string()))?;
        Mvr::read(bytes).map_err(invalid)
    })
    .await
    .map_err(|error| CommandError::Internal(error.to_string()))?
}

/// What a planned fixture is, when its GDTF says.
struct Known<'a> {
    definition: &'a FixtureDefinition,
    gdtf: FileHash,
    mode: &'a str,
}

fn known<'a>(plan: &'a Plan, node: &'a mvr_import::Node) -> Option<Known<'a>> {
    let id = node.fixture.as_ref()?.definition.as_ref()?;
    let (gdtf, mode) = id.split_once('/')?;
    Some(Known {
        definition: &plan.definitions[id],
        gdtf: gdtf.parse().ok()?,
        mode,
    })
}

/// What the one mode of an imported definition takes.
fn channels(definition: &FixtureDefinition) -> i64 {
    let mode = definition.modes.first();
    mode.map_or(0, |mode| mode.channels.len() as i64)
}

/// The same venue and object give the same id on every device, and no two
/// venues share one.
fn node_id(venue_id: &str, object: &str) -> String {
    let digest = Sha256::digest(format!("{venue_id}/{}", object.to_ascii_lowercase()));
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&digest[..16]);
    uuid::Builder::from_custom_bytes(bytes)
        .into_uuid()
        .to_string()
}

/// The rows an import writes: what the venue holds until someone edits it.
struct Rig {
    /// The root, then one node per planned node, in the plan's order.
    rows: VenueGraphRows,
    patch: Vec<PatchedFixture>,
}

impl Rig {
    fn of(plan: &Plan, venue_id: &str, root: &str, archive: &FileHash) -> Result<Self, String> {
        let node = |id: String, kind: NodeKind, catalog_ref, label, placement| VenueNode {
            id,
            venue_id: venue_id.to_owned(),
            kind: kind.as_str().to_owned(),
            catalog_ref,
            label,
            placement,
        };
        let mut nodes = vec![node(root.to_owned(), NodeKind::Venue, None, None, None)];
        let mut patch = Vec::new();
        // Each planned node's parent here, and its transform from it.
        let mut placed: Vec<(String, DMat4)> = Vec::new();
        for planned in &plan.nodes {
            let object = planned.object;
            let id = node_id(venue_id, &object.uuid);
            let label = Some(object.name.clone()).filter(|name| !name.is_empty());
            let local = planned.local.matrix();
            let (parent, local) = match object.parent {
                None => (root.to_owned(), local),
                // Nothing hangs from a light here, so what the file hangs from
                // one hangs beside it.
                Some(p) if plan.nodes[p].fixture.is_some() => {
                    (placed[p].0.clone(), placed[p].1 * local)
                }
                Some(p) => (nodes[p + 1].id.clone(), local),
            };
            placed.push((parent.clone(), local));
            let transform = LocalTransform::from_matrix(local)
                .map_err(|error| format!("{} {}: {error}", object.kind, object.uuid))?;
            let edge = Some(Edge::free(parent, transform));

            let in_archive = format!("mvr:{archive}/{}", object.uuid);
            let Some(fixture) = &planned.fixture else {
                nodes.push(node(id, NodeKind::Piece, Some(in_archive), label, edge));
                continue;
            };
            let row = PatchedFixture {
                id: id.clone(),
                uid: None,
                venue_id: venue_id.to_owned(),
                universe: fixture.patch.map(|at| at.universe().into()),
                address: fixture.patch.map(|at| at.address().into()),
                num_channels: 0,
                manufacturer: String::new(),
                model: object.gdtf_spec.clone().unwrap_or_default(),
                mode_name: object.gdtf_mode.clone().unwrap_or_default(),
                fixture_path: String::new(),
                label: label.clone(),
                // The file's addresses are somebody's choice.
                address_pinned: fixture.patch.is_some(),
            };
            let (row, looks) = match known(plan, planned) {
                None => (row, in_archive),
                Some(known) => {
                    let path = imported::fixture_path(venue_id, &known.gdtf, known.mode);
                    let row = PatchedFixture {
                        num_channels: channels(known.definition),
                        manufacturer: known.definition.manufacturer.clone(),
                        model: known.definition.model.clone(),
                        mode_name: known.mode.to_owned(),
                        fixture_path: path.clone(),
                        ..row
                    };
                    (row, path)
                }
            };
            nodes.push(node(id, NodeKind::Fixture, Some(looks), label, edge));
            patch.push(row);
        }
        let rows = VenueGraphRows {
            nodes,
            ..VenueGraphRows::default()
        };
        Ok(Self { rows, patch })
    }

    /// The matrices that take the archive to the venue's `rows`, or what about
    /// them no matrix can say.
    fn moves<'a>(
        &self,
        plan: &'a Plan,
        rows: &VenueGraphRows,
        patch: &[PatchedFixture],
    ) -> Result<Vec<(&'a str, Matrix)>, String> {
        let want = &self.rows.nodes[1..];
        let held: HashMap<&str, &VenueNode> =
            rows.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
        let (patched, wanted) = (addressed(patch), addressed(&self.patch));

        if !rows.constraints.is_empty() {
            return Err("a joint check was added".into());
        }

        let mut stored = Vec::new();
        for (planned, want) in plan.nodes.iter().zip(want) {
            let name = want.label.as_deref().unwrap_or(&planned.object.kind);
            let Some(have) = held.get(want.id.as_str()) else {
                return Err(format!("{name} was removed"));
            };
            if (&have.kind, &have.catalog_ref, &have.label)
                != (&want.kind, &want.catalog_ref, &want.label)
            {
                return Err(format!("{name} was renamed or replaced"));
            }
            if patched.get(want.id.as_str()) != wanted.get(want.id.as_str()) {
                return Err(format!("{name} was repatched"));
            }
            let params = rows.params.get(&want.id);
            if params.is_some_and(|params| params.values().any(|value| *value != 0.0)) {
                return Err(format!("{name} was aimed or resized"));
            }
            match (&have.placement, &want.placement) {
                (
                    Some(Edge {
                        parent,
                        attachment: Attachment::Free(transform),
                    }),
                    Some(edge),
                ) if *parent == edge.parent => stored.push(transform.matrix()),
                _ => return Err(format!("{name} was hung somewhere else")),
            }
        }

        // Every wanted node is there, so any more are new.
        if rows.nodes.len() != self.rows.nodes.len() {
            let ours = |id: &str| self.rows.nodes.iter().any(|n| n.id == id);
            let added = rows.nodes.iter().find(|n| !ours(&n.id));
            let name = added.and_then(|n| n.label.as_deref());
            return Err(format!("{} was added", name.unwrap_or("something")));
        }

        let mut moves = Vec::new();
        for (index, planned) in plan.nodes.iter().enumerate() {
            let object = planned.object;
            let local = match object.parent {
                Some(p) if plan.nodes[p].fixture.is_some() => stored[p].inverse() * stored[index],
                _ => stored[index],
            };
            let matrix = LocalTransform::from_matrix(local)
                .ok()
                .and_then(|local| plan.matrix(index, local))
                .ok_or_else(|| format!("{} cannot be placed in the file", object.name))?;
            if matrix != object.matrix {
                // Its matrix is from that part, and the plan has it from the
                // parent itself.
                if object.child_position.is_some() {
                    return Err(format!(
                        "{} is mounted on a part of its parent that Luma does not place",
                        object.name
                    ));
                }
                moves.push((object.uuid.as_str(), matrix));
            }
        }
        Ok(moves)
    }
}

/// What a patch row says that an export would have to write, by node.
fn addressed(patch: &[PatchedFixture]) -> HashMap<&str, impl PartialEq + '_> {
    patch
        .iter()
        .map(|row| {
            let place = (row.universe, row.address, row.num_channels);
            let mode = (row.mode_name.as_str(), row.fixture_path.as_str());
            (row.id.as_str(), (place, mode, row.label.as_deref()))
        })
        .collect()
}

#[cfg(test)]
pub(crate) mod tests;
