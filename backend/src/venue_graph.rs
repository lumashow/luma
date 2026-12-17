//! [`luma_scene::venue`] owns the model and the maths;
//! [`crate::database::local::venue_graph`] owns the rows. This module is the
//! one place they meet, plus the one thing neither can do alone: supply the
//! geometry a socket resolves against.
//!
//! # Solve on every read
//!
//! There is no pose cache. A solve is a depth-first walk with a socket-frame
//! build and a 4x4 multiply per node, tens of microseconds against a 16 ms
//! frame, and a cache would be a second source of truth with no way to tell it
//! is stale.
//!
//! # A venue without its root
//!
//! Creating a venue writes its root node in the same transaction, so a venue
//! with no root is one whose rows are still arriving from sync. Every reader
//! sees it as empty; nothing here writes one in.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use luma_scene::catalog::{FixtureDefinitions, VenueSockets};
use luma_scene::venue::{
    resolve as resolve_graph, Node, NodeKind, Params, ResolvedVenue, VenueGraph,
};
use luma_scene::venue_tiles::TileMap;

use crate::database::local;
use crate::database::local::venue_access::{AuthorizedVenue, VenueAccess, Write};
use crate::models::venue_graph::VenueGraphRows;

/// Eager and shared because [`VenueSockets::load`] reads every GLB in the
/// palette, and a venue is solved on every read: paying that per solve would be
/// the one thing that makes the solve not free. Keyed by the root because the
/// root decides both the meshes and the fixture housings. The app sees one
/// root; the script-test runner sees one per test, all in one process, so a
/// load (a few hundred milliseconds) must not stall every other root's solve.
pub fn sockets(resources_root: &Path) -> Result<&'static VenueSockets, String> {
    type Loaded = OnceLock<Result<VenueSockets, String>>;
    static SOCKETS: OnceLock<Mutex<HashMap<PathBuf, &'static Loaded>>> = OnceLock::new();
    // The map's lock only finds the root's cell; the load runs outside it, so
    // a root being loaded holds up only its own callers, never another root's.
    let cell: &'static Loaded = *SOCKETS
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .entry(resources_root.to_path_buf())
        .or_insert_with(|| Box::leak(Box::default()));
    cell.get_or_init(|| {
        VenueSockets::load(
            crate::resources::meshes_root(Some(resources_root)),
            std::sync::Arc::new(BundledFixtures(resources_root.to_path_buf())),
        )
        .map_err(|e| format!("the stage catalog could not be resolved: {e}"))
    })
    .as_ref()
    .map_err(Clone::clone)
}

/// Keyed by `fixture_path` — which is what a fixture node's `catalog_ref`
/// carries, the same way a piece node's carries its mesh — so the supply needs
/// no patch, no venue and no database to place a light off its housing. The
/// parse is [`crate::fixtures::definition`]'s, read once per file and memoized
/// by the supply.
pub struct BundledFixtures(pub std::path::PathBuf);

impl FixtureDefinitions for BundledFixtures {
    fn definition(&self, fixture_path: &str) -> Option<luma_scene::definition::Definition> {
        crate::fixtures::definition(&self.0, fixture_path)
            .ok()
            .map(|def| luma_scene::definition::Definition::from(&*def))
    }

    fn revision(&self) -> u64 {
        crate::fixtures::custom::revision()
    }
}

pub async fn resolved(
    access: &mut impl AuthorizedVenue,
    resources_root: &Path,
) -> Result<ResolvedVenue, String> {
    let graph = graph(access).await?;
    Ok(resolve_graph(&graph, sockets(resources_root)?))
}

/// Beside [`resolved`] because it is the same two inputs: the graph, and the
/// catalog geometry it resolves against. The map itself is
/// [`luma_scene::venue_tiles`], which is where a piece's measured extent is
/// already read.
pub async fn tiles(
    access: &mut impl AuthorizedVenue,
    resources_root: &Path,
    options: TileMap,
) -> Result<String, String> {
    let venue = resolved(access, resources_root).await?;
    Ok(options.draw(&venue, sockets(resources_root)?.catalog()))
}

/// One call rather than two, because the second half is what gets forgotten:
/// writing the rows tells the derived-group cache the rig moved, and only the
/// commit can tell it the rows are *visible* — a reader that got in between
/// the two refilled it from the graph the commit was about to replace. See
/// [`crate::database::local::venue_graph`] for why it takes both.
pub async fn commit_graph(access: VenueAccess<'_, Write>) -> Result<(), String> {
    access.commit().await?;
    local::venue_graph::rig_changed();
    Ok(())
}

pub async fn graph(access: &mut impl AuthorizedVenue) -> Result<VenueGraph, String> {
    graph_of(&local::venue_graph::get_graph(access).await?)
}

/// A venue whose root has not synced yet is empty.
///
/// The empty graph still needs a root to be a graph. Its id is the nil UUID,
/// which is no row's: the real root's id is random and unknown until it
/// arrives, so nothing can be written under this one.
fn graph_of(rows: &VenueGraphRows) -> Result<VenueGraph, String> {
    if !rows
        .nodes
        .iter()
        .any(|node| node.kind == NodeKind::Venue.as_str())
    {
        return Ok(VenueGraph::new(Node {
            id: uuid::Uuid::nil().to_string(),
            kind: NodeKind::Venue,
            catalog_ref: None,
            label: None,
            params: Params::default(),
        }));
    }
    rows.to_graph()
        .ok_or_else(|| "this venue's graph does not have exactly one root".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use luma_scene::catalog::FIXTURE_CLAMP_SOCKET;
    use luma_scene::venue::{FLOOR_SOCKET, RIG_SOCKET};

    const RESOURCES_ROOT: &str = "resources";

    use crate::models::venue_graph::{NodePlacement, VenueConstraint, VenueGraphRows, VenueNode};
    use std::collections::BTreeMap;

    /// Every `fixture:*` ref in [`rig_rows`] is answered with one stated
    /// housing: the rig names no definition the shipped bundle has, which
    /// would hang every light by its pivot.
    fn stated_supply() -> VenueSockets {
        VenueSockets::load(
            crate::resources::meshes_root(Some(Path::new(RESOURCES_ROOT))),
            std::sync::Arc::new(luma_scene::catalog::StatedHousing::stock_head()),
        )
        .expect("the catalog resolves")
    }

    /// The room `luma-scene`'s `venue_poses` tests build, as the rows a venue
    /// stores — deliberately asymmetric, one of every way a node can be placed
    /// and a violated far end. Parents come before their children.
    fn rig_rows() -> VenueGraphRows {
        let mut nodes = Vec::new();
        let mut params: BTreeMap<String, BTreeMap<String, f64>> = BTreeMap::new();

        // `(my socket, parent, their socket, roll)`.
        type At<'a> = (&'a str, &'a str, &'a str, f64);
        let mut node = |id: &str, kind: &str, catalog_ref: Option<&str>, at: Option<At<'_>>| {
            nodes.push(VenueNode {
                id: id.into(),
                venue_id: "rig".into(),
                kind: kind.into(),
                catalog_ref: catalog_ref.map(Into::into),
                label: (kind == "venue").then(|| "Golden room".into()),
                placement: at.map(|(my, parent, their, roll)| NodePlacement {
                    parent: parent.into(),
                    my_socket: my.into(),
                    their_socket: their.into(),
                    roll,
                }),
            });
        };
        node("venue", "venue", None, None);
        node(
            "deck_a",
            "stage",
            Some("stage_lab/stage_praticavel_2x1x1.glb"),
            Some(("bottom", "venue", FLOOR_SOCKET, 0.4)),
        );
        node(
            "deck_b",
            "stage",
            Some("stage_lab/stage_praticavel_1x1.glb"),
            Some(("edge_left", "deck_a", "edge_right", 0.0)),
        );
        node(
            "tower",
            "tower",
            Some("truss/straight"),
            Some(("end_a", "deck_a", "corner_fl", 0.0)),
        );
        node(
            "corner",
            "piece",
            Some("truss/corner"),
            Some(("face_-x", "tower", "end_b", 0.0)),
        );
        node(
            "run",
            "run",
            Some("truss/straight"),
            Some(("end_a", "corner", "face_-z", 0.0)),
        );
        node(
            "post",
            "tower",
            Some("truss/straight"),
            Some(("end_a", "deck_a", "corner_br", 0.0)),
        );
        node(
            "flown",
            "fixture",
            Some("fixture:flown"),
            Some((FIXTURE_CLAMP_SOCKET, "venue", RIG_SOCKET, 0.0)),
        );
        node(
            "uplight",
            "fixture",
            Some("fixture:uplight"),
            Some((FIXTURE_CLAMP_SOCKET, "venue", FLOOR_SOCKET, 1.1)),
        );
        node(
            "aimed",
            "fixture",
            Some("fixture:aimed"),
            Some((FIXTURE_CLAMP_SOCKET, "venue", RIG_SOCKET, 0.0)),
        );
        node(
            "flown_truss",
            "run",
            Some("truss/straight"),
            Some(("seat", "venue", RIG_SOCKET, 0.0)),
        );
        node(
            "under_truss",
            "fixture",
            Some("fixture:under"),
            Some((FIXTURE_CLAMP_SOCKET, "flown_truss", "face_-y", 0.0)),
        );
        node(
            "wall",
            "array",
            Some("stage_lab/speaker_dbr15.glb"),
            Some(("mount", "venue", FLOOR_SOCKET, 0.0)),
        );

        let mut param = |id: &str, entries: &[(&str, f64)]| {
            params.insert(
                id.into(),
                entries.iter().map(|(k, v)| ((*k).into(), *v)).collect(),
            );
        };
        param("deck_a", &[("u", 1.5), ("v", -2.25), ("trim", 0.0)]);
        param("tower", &[("span", 4.5)]);
        param("run", &[("span", 6.0)]);
        param("post", &[("span", 2.0)]);
        param("flown", &[("u", -1.0), ("v", 3.0), ("trim", 6.5)]);
        param("uplight", &[("u", 2.0), ("v", 0.5)]);
        param("flown_truss", &[("span", 3.0)]);
        param(
            "aimed",
            &[
                ("u", 1.0),
                ("v", -2.0),
                ("trim", 5.0),
                ("pan", 0.6),
                ("tilt", 0.9),
            ],
        );
        param(
            "wall",
            &[("count", 5.0), ("span", 4.0), ("u", 0.0), ("v", 0.0)],
        );

        VenueGraphRows {
            nodes,
            params,
            constraints: vec![VenueConstraint {
                node_id: "run".into(),
                my_socket: "end_b".into(),
                target_node: "tower".into(),
                target_socket: "end_a".into(),
            }],
            memberships: Vec::new(),
        }
    }

    /// A light hung before its venue's spec arrived, or before the spec was
    /// corrected, hangs by what the spec says now.
    #[test]
    fn a_venue_fixture_hangs_by_the_spec_it_has_now() {
        use crate::fixtures::custom;
        use luma_scene::venue::NodeSockets;
        let root = crate::resources::source_resources_root().expect("the shipped bundle");
        let id = uuid::Uuid::new_v4().to_string();
        let light = Node {
            id: "light".into(),
            kind: NodeKind::Fixture,
            catalog_ref: Some(custom::fixture_path(&id)),
            label: None,
            params: Params::default(),
        };
        let clamp = || sockets(&root).unwrap().sockets(&light)[0].position.length();
        let absent = clamp();

        let mut spec = custom::par_for_tests();
        custom::hold(&id, "venue", &spec.to_string());
        let first = clamp();
        assert!(first > absent, "{first} vs {absent}");

        // The head turns 20 cm further from the clamp than was written.
        let pivot = spec["rig"]["body"]["tilt_y"].as_f64().unwrap();
        spec["rig"]["body"]["tilt_y"] = (pivot + 0.2).into();
        custom::hold(&id, "venue", &spec.to_string());
        assert!(clamp() > first + 0.1, "{} vs {first}", clamp());
    }

    /// Each resources root answers with its own housings: a second root is not
    /// served the first root's supply.
    #[test]
    fn each_resources_root_gets_its_own_sockets() {
        use luma_scene::venue::NodeSockets;
        let bundled = crate::resources::source_resources_root().expect("the shipped bundle");
        let empty = tempfile::tempdir().expect("a temp dir");
        let mover = Node {
            id: "mover".into(),
            kind: NodeKind::Fixture,
            catalog_ref: Some("lib:chauvet/rogue-r2-spot".into()),
            label: None,
            params: Params::default(),
        };
        let clamp =
            |root: &Path| sockets(root).expect("the catalog resolves").sockets(&mover)[0].position;

        let real = clamp(&bundled);
        let unknown = clamp(empty.path());
        assert!(
            real.length() > 0.01,
            "a known moving head hangs off its housing's top"
        );
        assert!(
            unknown.length() < 1e-9,
            "a root without the fixture hangs it by its origin, not by another root's housing"
        );
        assert!(std::ptr::eq(
            sockets(&bundled).unwrap(),
            sockets(&bundled).unwrap()
        ));
    }

    /// A venue's rows load into the room they were admitted as.
    ///
    /// Rows are read back with `insert_placed` and `load_constraint`, which
    /// skip the checks `attach` and `constrain` make when a node or a check is
    /// first written. The same rows built the checked way are the same room:
    /// every pose, open end and far-end report is the same.
    #[test]
    fn rows_load_into_the_room_they_were_admitted_as() {
        use luma_scene::venue::Constraint;

        let rows = rig_rows();
        let supply = stated_supply();
        let node_of = |row: &VenueNode| Node {
            id: row.id.clone(),
            kind: NodeKind::from_name(&row.kind).expect("a known kind"),
            catalog_ref: row.catalog_ref.clone(),
            label: row.label.clone(),
            params: rows
                .params
                .get(&row.id)
                .map(|p| p.iter().map(|(k, v)| (k.clone(), *v)).collect())
                .unwrap_or_default(),
        };
        let root = rows.nodes.iter().find(|row| row.placement.is_none());
        let mut admitted = VenueGraph::new(node_of(root.expect("the rig has a root")));
        for row in &rows.nodes {
            let Some(placement) = &row.placement else {
                continue;
            };
            admitted.insert(node_of(row));
            admitted
                .attach(&row.id, placement.edge(), &supply)
                .unwrap_or_else(|e| panic!("{}: {e}", row.id));
        }
        for c in &rows.constraints {
            admitted
                .constrain(
                    Constraint {
                        node: c.node_id.clone(),
                        my_socket: c.my_socket.clone(),
                        target_node: c.target_node.clone(),
                        target_socket: c.target_socket.clone(),
                    },
                    &supply,
                )
                .expect("both ends exist and mate");
        }

        let solve = |graph: &VenueGraph| {
            serde_json::to_value(crate::models::venue_graph::ResolvedVenue::from(
                &resolve_graph(graph, &supply),
            ))
            .expect("a resolved venue serializes")
        };
        let loaded = solve(&rows.to_graph().expect("the rig has a root"));
        assert_eq!(loaded, solve(&admitted));

        assert_eq!(loaded["warnings"], serde_json::json!([]));
        for row in &rows.nodes {
            assert!(
                loaded["nodes"]
                    .as_array()
                    .expect("nodes")
                    .iter()
                    .any(|node| node["id"] == row.id.as_str()),
                "{} is not in the room",
                row.id
            );
        }
        assert_eq!(
            loaded["constraints"][0]["status"], "violated",
            "the far end is violated by construction"
        );
    }
}
