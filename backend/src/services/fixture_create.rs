//! A fixture is two rows: a `fixtures` row (the paperwork — definition, mode,
//! universe, address) and a `venue_nodes` row (the thing in the room, and where
//! it hangs). A light never exists without a place in the room.
//!
//! There is nowhere else to make a fixture.
//!
//! [`delete`] is their dual, and for the same reason: the row and the node go
//! together or neither goes. Deleting only the paperwork left a node the
//! resolver kept posing — a light in the render that nothing in the patch
//! could name.
//!
//! # Naming
//!
//! [`ModelNumbering`] lives
//! here rather than in the derivation because a name is minted when the fixture
//! is made: what a light is called is a fact about the row, not something a
//! solve recomputes.

use std::collections::{BTreeMap, BTreeSet};

use luma_scene::patch::Footprint;
use luma_scene::venue::Edge;
use uuid::Uuid;

use crate::database::local::fixtures as fixtures_db;
use crate::database::local::venue_access::{VenueAccess, Write};
use crate::database::local::venue_graph as venue_graph_db;
use crate::fixtures::imported;
use crate::models::fixtures::{Patch, PatchedFixture};
use crate::models::venue_graph::VenueNode;
use crate::services::patch::{PatchError, Patched};
use crate::venue_graph;

/// A counter rather than a function of the row list, because a batch writes
/// several rows before any of them are read back: each call consumes its
/// number, so eight movers distributed in one transaction number 1..8 instead
/// of all claiming 1.
#[derive(Debug, Default, Clone)]
pub struct ModelNumbering(BTreeMap<String, usize>);

impl ModelNumbering {
    /// By the **highest number claimed**, not by how many rows there are:
    /// deleting `Aura 2` out of three must not make the next one `Aura 3`
    /// again. A label that is not `<term> <n>` — anything a human renamed —
    /// claims nothing, which is the right answer both ways round: it does not
    /// hold a number hostage, and nothing will be minted on top of it.
    pub fn seeded_by_labels<'a>(labels: impl IntoIterator<Item = &'a str>) -> ModelNumbering {
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for label in labels {
            let Some((term, n)) = Self::split(label) else {
                continue;
            };
            let claimed = counts.entry(term.to_string()).or_default();
            *claimed = (*claimed).max(n);
        }
        ModelNumbering(counts)
    }

    pub fn term(label: &str) -> Option<&str> {
        Self::split(label).map(|(term, _)| term)
    }

    fn split(label: &str) -> Option<(&str, usize)> {
        let (term, n) = label.rsplit_once(' ')?;
        Some((term, n.parse().ok()?))
    }

    pub fn next(&mut self, term: &str) -> String {
        let n = self.0.entry(term.to_string()).or_default();
        *n += 1;
        format!("{term} {n}")
    }
}

#[derive(Debug, Clone)]
pub struct NewFixture<'a> {
    pub manufacturer: &'a str,
    pub model: &'a str,
    pub mode_name: &'a str,
    pub fixture_path: &'a str,
    /// What shape its node is: its definition's path, which the socket supply
    /// reads the housing off to put the clamp on top of the body instead of at
    /// its pivot. For a light with no definition, a model or nothing.
    pub catalog_ref: Option<&'a str>,
    /// What its mode takes, patched or not.
    pub channels: u16,
    /// Where it lands, already admitted against the patch by the caller — which
    /// is what makes this function unable to refuse anything. `None` for a
    /// fixture that is not in the patch: one DMX does not drive (a laser
    /// projector), or one nobody has patched.
    pub footprint: Option<Footprint>,
    /// Whether a human typed this address, in which case the allocator leaves
    /// it alone.
    pub pinned: bool,
    pub name: Naming<'a>,
    /// Where it hangs, already admitted against the graph by the caller.
    pub placement: Edge,
}

/// An enum rather than an explicit label beside an optional prefix, because
/// "given *and* minted" is not a thing anybody can mean, so it should not be a
/// pair anybody can construct.
#[derive(Debug, Clone)]
pub enum Naming<'a> {
    Given(String),
    Minted(Option<&'a str>),
}

/// The node carries the **same id** as the row — the contract
/// [`luma_scene::patch::BlockId::fixture`] states — so a placement is found by
/// looking up the fixture, with no join table between them.
pub async fn create(
    access: &mut VenueAccess<'_, Write>,
    numbering: &mut ModelNumbering,
    spec: NewFixture<'_>,
) -> Result<PatchedFixture, PatchError> {
    let label = match spec.name {
        Naming::Given(label) => label,
        Naming::Minted(term) => numbering.next(term.unwrap_or(spec.model)),
    };
    imported::admit(access, spec.fixture_path).await?;
    let fixture = PatchedFixture {
        id: Uuid::new_v4().to_string(),
        uid: Some(access.principal().to_owned()),
        venue_id: access.venue_id().to_owned(),
        patch: match spec.footprint {
            Some(footprint) => footprint.into(),
            None if spec.channels == 0 => Patch::NotDmx,
            None => Patch::Unpatched,
        },
        num_channels: spec.channels.into(),
        manufacturer: spec.manufacturer.to_owned(),
        model: spec.model.to_owned(),
        mode_name: spec.mode_name.to_owned(),
        fixture_path: spec.fixture_path.to_owned(),
        label: Some(label),
        address_pinned: spec.pinned && spec.footprint.is_some(),
        fixture_number: None,
        multipatch_of: None,
        invert_pan: false,
        invert_tilt: false,
    };
    fixtures_db::insert_fixture(access, &fixture).await?;
    venue_graph_db::insert_node_with_id(
        access,
        &fixture.id,
        luma_scene::venue::NodeKind::Fixture.as_str(),
        spec.catalog_ref,
        fixture.label.as_deref(),
        Some(&spec.placement),
    )
    .await?;
    Ok(fixture)
}

/// `patched` is the patch as it is now, because something may have been patched
/// into the gap since.
pub async fn restore(
    access: &mut VenueAccess<'_, Write>,
    patched: &mut Patched,
    row: &PatchedFixture,
    node: &VenueNode,
) -> Result<(), PatchError> {
    patched.readmit(row)?;
    fixtures_db::insert_fixture(access, row).await?;
    venue_graph_db::insert_node_with_id(
        access,
        &node.id,
        &node.kind,
        node.catalog_ref.as_deref(),
        node.label.as_deref(),
        node.placement.as_ref(),
    )
    .await?;
    Ok(())
}

/// Delete nodes and everything that hangs on them, at any depth: the dual of
/// [`create`], and the only door out. The patch page, `delete_subtrees` and a
/// re-distribution come through here, which is what makes "the row is gone but
/// the resolver still poses it" unrepresentable rather than merely unlikely. A
/// light can carry a light, so the walk is the same whatever is named: every
/// light in it takes its patch row. The nodes' params and any constraint
/// naming them go too.
///
/// An id this venue does not hold is satisfied: a list taken before a delete
/// names nodes that went with their parent. One with a patch row and no node
/// loses the row. The root is the room itself and stays.
///
/// The nodes are dropped through [`venue_graph_db::delete_nodes`] rather than
/// with a `DELETE` of its own, because that module owns the promise that a
/// graph write drops the derived-group cache.
///
/// # Why this is a function and not a constraint
///
/// SQLite cannot express a foreign key over part of a table, so the schema-level
/// form would be `AFTER DELETE ON fixtures` deleting the node. Rejected twice
/// over: the derived-group cache is an in-process read cache over
/// `venue_nodes`, and a trigger firing behind it would leave the group tree
/// stale with nothing able to notice; and every one of these tables is guarded
/// by a `BEFORE DELETE` write-admission trigger, so SQL that runs outside an
/// armed, accepting session — a migration, a repair script — is refused rather
/// than trusted. This function is the door, and it is the only one.
pub async fn delete(access: &mut VenueAccess<'_, Write>, ids: &[String]) -> Result<(), PatchError> {
    if ids.is_empty() {
        return Ok(());
    }
    let present = venue_graph_db::nodes_in_venue(access, ids).await?;
    let graph = venue_graph::graph(access).await?;
    let starts = present
        .iter()
        .map(String::as_str)
        .filter(|id| *id != graph.root());
    let mut doomed: BTreeSet<_> = graph.walk_from(starts).into_iter().collect();
    // Delete a patch even if its node has not synced yet.
    let mut patches = doomed.clone();
    patches.extend(ids.iter().map(String::as_str));
    for id in patches {
        fixtures_db::delete_fixture(access, id).await?;
    }
    // Order overlapping selections by the room's walk, then include any
    // detached nodes that the walk could not reach.
    let mut nodes = graph.subtree(graph.root());
    nodes.retain(|id| doomed.remove(id.as_str()));
    nodes.extend(doomed.into_iter().map(str::to_owned));
    venue_graph_db::delete_nodes(access, &nodes).await?;
    Ok(())
}

pub async fn numbering(access: &mut VenueAccess<'_, Write>) -> Result<ModelNumbering, PatchError> {
    let rows = fixtures_db::get_patched_fixtures(access).await?;
    Ok(ModelNumbering::seeded_by_labels(
        rows.iter().filter_map(|row| row.label.as_deref()),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_run_per_model_in_creation_order() {
        let mut numbering = ModelNumbering::default();
        let names: Vec<String> = ["Aura", "Rogue R2 Spot", "Aura", "Aura"]
            .iter()
            .map(|model| numbering.next(model))
            .collect();
        assert_eq!(names, ["Aura 1", "Rogue R2 Spot 1", "Aura 2", "Aura 3"]);
    }

    #[test]
    fn seeding_continues_the_venues_own_count() {
        let mut numbering =
            ModelNumbering::seeded_by_labels(["Aura 1", "Aura 2", "Aura 3", "Aura 4", "Par 64 1"]);
        assert_eq!(numbering.next("Par 64"), "Par 64 2");
        assert_eq!(numbering.next("Aura"), "Aura 5");
        assert_eq!(numbering.next("Rogue R2 Spot"), "Rogue R2 Spot 1");
    }

    #[test]
    fn a_gap_does_not_reissue_a_number() {
        let mut numbering = ModelNumbering::seeded_by_labels(["Aura 1", "Aura 3"]);
        assert_eq!(numbering.next("Aura"), "Aura 4");
    }

    #[test]
    fn a_hand_written_name_claims_nothing() {
        let mut numbering = ModelNumbering::seeded_by_labels(["House left key", "Aura 2", "Aura"]);
        assert_eq!(numbering.next("Aura"), "Aura 3");
        assert_eq!(numbering.next("House left"), "House left 1");
    }
}
