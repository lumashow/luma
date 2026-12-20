//! The three venue-graph tables.
//!
//! Rows in, rows out. Nothing here knows what a socket is or where a piece
//! ends up — that is [`crate::venue_graph`]'s business, and the split is what
//! keeps the resolver testable without a database and this module testable
//! without a GLB.
//!
//! One exception, deliberate: every write here moves [`rig_generation`], which
//! is how the derived-group cache learns the rig moved. The group tree is
//! *derived from this graph*, and the cache that holds it is a read cache over
//! these rows. Making each of the
//! eight callers remember to invalidate is how six of them came to forget —
//! moving a truss left every selection of a derived group
//! answering with the old split. The one place that can promise the cache is
//! not stale is the place the rows change.
//!
//! Twice, though. Early — before the transaction commits — because the cache
//! is a pure read cache: dropping it when a write might still roll back costs
//! one reload, and keeping it when a write lands costs a wrong answer. And
//! again by whoever owns the transaction once it commits
//! ([`crate::venue_graph::commit_graph`]): dropping the cache inside the
//! transaction closes the window *before* the write and opens one after it — a
//! reader arriving between the last write and the commit sees the old rows and
//! refills the cache with an answer already wrong when it lands.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};

use luma_scene::venue::{Edge, EdgeColumns};
use uuid::Uuid;

use crate::database::local::deletes;
use crate::database::local::venue_access::{AuthorizedVenue, VenueAccess, Write};
use crate::fixtures::imported::belongs_to;
use crate::models::venue_graph::{
    NodeRole, VenueConstraint, VenueGraphRows, VenueMembership, VenueNode,
};
use crate::sync::triggers;

static RIG_GENERATION: AtomicU64 = AtomicU64::new(0);

/// How many times this process has changed a venue's fixtures, groups or
/// graph. Anything derived from those rows is current while this has not
/// moved.
pub fn rig_generation() -> u64 {
    RIG_GENERATION.load(Ordering::SeqCst)
}

pub fn rig_changed() {
    RIG_GENERATION.fetch_add(1, Ordering::SeqCst);
}

/// The tables a venue's rig is derived from: a write to any of them, local or
/// downloaded by sync, moves [`rig_generation`].
pub const RIG_TABLES: &[&str] = &[
    "fixtures",
    "fixture_groups",
    "fixture_group_members",
    "venue_nodes",
    "venue_node_params",
    "venue_constraints",
];

/// One `venue_nodes` row as SQLite hands it over: the placement as nullable
/// columns, which the schema's CHECK keeps to none, a joint or a transform.
#[derive(sqlx::FromRow)]
struct NodeRow {
    id: String,
    venue_id: String,
    kind: String,
    catalog_ref: Option<String>,
    label: Option<String>,
    parent_id: Option<String>,
    my_socket: Option<String>,
    their_socket: Option<String>,
    roll: Option<f64>,
    transform: Option<String>,
    parent_geometry: Option<String>,
    sibling_order: Option<u32>,
    role: Option<NodeRole>,
    focus_id: Option<String>,
}

impl TryFrom<NodeRow> for VenueNode {
    type Error = String;

    fn try_from(row: NodeRow) -> Result<Self, String> {
        let unreadable = |error: &dyn std::fmt::Display| {
            format!("Failed to read where venue node {} hangs: {error}", row.id)
        };
        let columns = EdgeColumns {
            parent: row.parent_id,
            sibling_order: row.sibling_order,
            my_socket: row.my_socket,
            their_socket: row.their_socket,
            roll: row.roll,
            parent_geometry: row.parent_geometry,
            transform: row
                .transform
                .as_deref()
                .map(serde_json::from_str)
                .transpose()
                .map_err(|error| unreadable(&error))?,
        };
        let placement = if columns == EdgeColumns::default() {
            None
        } else {
            Some(Edge::try_from(columns).map_err(|error| unreadable(&error))?)
        };
        Ok(VenueNode {
            id: row.id,
            kind: row.kind,
            catalog_ref: row
                .catalog_ref
                .filter(|path| belongs_to(path, &row.venue_id)),
            venue_id: row.venue_id,
            label: row.label,
            placement,
            role: row.role,
            focus: row.focus_id,
        })
    }
}

/// The placement columns a write binds, in the order every statement here
/// names them: parent, the two sockets, roll, transform, the geometry it is
/// from, order. All NULL for the root.
type PlacementBinds = (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<f64>,
    Option<String>,
    Option<String>,
    Option<u32>,
);

fn placement_binds(placement: Option<&Edge>) -> PlacementBinds {
    let columns = placement
        .cloned()
        .map(EdgeColumns::from)
        .unwrap_or_default();
    (
        columns.parent,
        columns.my_socket,
        columns.their_socket,
        columns.roll,
        columns
            .transform
            .map(|transform| serde_json::json!(transform).to_string()),
        columns.parent_geometry,
        columns.sibling_order,
    )
}

pub async fn get_graph(access: &mut impl AuthorizedVenue) -> Result<VenueGraphRows, String> {
    let venue_id = access.venue_id().to_string();

    // Socketed lights have always taken their shape from the fixture row.
    // Their node may have a stale path, the fixture id or nothing. Free lights
    // can instead have their own model when the GDTF cannot be drawn.
    let nodes = sqlx::query_as::<_, NodeRow>(
        "SELECT node.id, node.venue_id, node.kind,
                CASE WHEN node.transform IS NULL OR node.catalog_ref = fixture.id
                     THEN COALESCE(fixture.fixture_path, node.catalog_ref)
                     ELSE node.catalog_ref END AS catalog_ref,
                node.label, node.parent_id, node.my_socket, node.their_socket, node.roll,
                node.transform, node.parent_geometry, node.sibling_order, node.role, node.focus_id
         FROM venue_nodes node
         LEFT JOIN fixtures fixture
                ON fixture.id = node.id AND node.kind = 'fixture'
         WHERE node.venue_id = ? ORDER BY node.id ASC",
    )
    .bind(&venue_id)
    .fetch_all(&mut *access.connection())
    .await
    .map_err(|e| format!("Failed to read venue nodes: {e}"))?
    .into_iter()
    .map(VenueNode::try_from)
    .collect::<Result<_, _>>()?;

    let param_rows: Vec<(String, String, f64)> = sqlx::query_as(
        "SELECT param.node_id, param.key, param.value
         FROM venue_node_params param
         JOIN venue_nodes node ON node.id = param.node_id
         WHERE node.venue_id = ? ORDER BY param.node_id ASC, param.key ASC",
    )
    .bind(&venue_id)
    .fetch_all(&mut *access.connection())
    .await
    .map_err(|e| format!("Failed to read venue node params: {e}"))?;

    let constraints = sqlx::query_as::<_, VenueConstraint>(
        "SELECT c.node_id, c.my_socket, c.target_node, c.target_socket
         FROM venue_constraints c
         JOIN venue_nodes node ON node.id = c.node_id
         WHERE node.venue_id = ? ORDER BY c.node_id ASC, c.my_socket ASC",
    )
    .bind(&venue_id)
    .fetch_all(&mut *access.connection())
    .await
    .map_err(|e| format!("Failed to read venue constraints: {e}"))?;

    let mut params: BTreeMap<String, BTreeMap<String, f64>> = BTreeMap::new();
    for (node_id, key, value) in param_rows {
        params.entry(node_id).or_default().insert(key, value);
    }

    let memberships = sqlx::query_as::<_, VenueMembership>(
        "SELECT id, fixture_id, group_id, head_index, display_order
         FROM fixture_group_members WHERE venue_id = ? ORDER BY id ASC",
    )
    .bind(&venue_id)
    .fetch_all(&mut *access.connection())
    .await
    .map_err(|e| format!("Failed to read venue group memberships: {e}"))?;

    Ok(VenueGraphRows {
        nodes,
        params,
        constraints,
        memberships,
    })
}

/// The venue's root node id, or `None` while its rows are still arriving from
/// sync.
pub async fn root_id(access: &mut impl AuthorizedVenue) -> Result<Option<String>, String> {
    let venue_id = access.venue_id().to_string();
    sqlx::query_scalar("SELECT id FROM venue_nodes WHERE venue_id = ? AND kind = 'venue'")
        .bind(venue_id)
        .fetch_optional(&mut *access.connection())
        .await
        .map_err(|e| format!("Failed to read the venue root: {e}"))
}

/// Insert a node under an id the caller chose: a new random one, a fixture's
/// (whose node id is its patch-row id) or a restored row's.
///
/// `placement` is `None` for the root and only for the root: a node is never
/// written without one, and the schema refuses one that tries.
pub async fn insert_node_with_id(
    access: &mut VenueAccess<'_, Write>,
    id: &str,
    kind: &str,
    catalog_ref: Option<&str>,
    label: Option<&str>,
    placement: Option<&Edge>,
) -> Result<(), String> {
    let venue_id = access.venue_id().to_string();
    let principal = access.principal().to_owned();
    let (parent, my_socket, their_socket, roll, transform, geometry, sibling_order) =
        placement_binds(placement);
    sqlx::query(
        "INSERT INTO venue_nodes
             (id, uid, venue_id, kind, catalog_ref, label,
              parent_id, my_socket, their_socket, roll, transform, parent_geometry, sibling_order)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(id)
    .bind(principal)
    .bind(venue_id)
    .bind(kind)
    .bind(catalog_ref)
    .bind(label)
    .bind(parent)
    .bind(my_socket)
    .bind(their_socket)
    .bind(roll)
    .bind(transform)
    .bind(geometry)
    .bind(sibling_order)
    .execute(&mut *access.connection())
    .await
    .map_err(|e| format!("Failed to insert venue node: {e}"))?;
    rig_changed();
    Ok(())
}

/// Restore the metadata and placement of an existing node without deleting
/// its relations.
pub async fn update_node(
    access: &mut VenueAccess<'_, Write>,
    node: &VenueNode,
) -> Result<(), String> {
    let venue_id = access.venue_id().to_string();
    let (parent, my_socket, their_socket, roll, transform, geometry, sibling_order) =
        placement_binds(node.placement.as_ref());
    sqlx::query(
        "UPDATE venue_nodes
         SET kind = ?, catalog_ref = ?, label = ?,
             parent_id = ?, my_socket = ?, their_socket = ?, roll = ?, transform = ?,
             parent_geometry = ?, sibling_order = ?
         WHERE id = ? AND venue_id = ?",
    )
    .bind(&node.kind)
    .bind(&node.catalog_ref)
    .bind(&node.label)
    .bind(parent)
    .bind(my_socket)
    .bind(their_socket)
    .bind(roll)
    .bind(transform)
    .bind(geometry)
    .bind(sibling_order)
    .bind(&node.id)
    .bind(venue_id)
    .execute(&mut *access.connection())
    .await
    .map_err(|e| format!("Failed to restore venue node: {e}"))?;
    rig_changed();
    Ok(())
}

/// Say what a node is for.
pub async fn set_role(
    access: &mut VenueAccess<'_, Write>,
    node_id: &str,
    role: Option<NodeRole>,
) -> Result<(), String> {
    sqlx::query("UPDATE venue_nodes SET role = ? WHERE id = ?")
        .bind(role)
        .bind(node_id)
        .execute(&mut *access.connection())
        .await
        .map_err(|e| format!("Failed to set a venue node's role: {e}"))?;
    Ok(())
}

/// Aim a light at a focus point, which has its role by now: the server takes
/// the rows in the order they are written and refuses a link to anything else.
pub async fn set_focus(
    access: &mut VenueAccess<'_, Write>,
    node_id: &str,
    focus: Option<&str>,
) -> Result<(), String> {
    let set = sqlx::query(
        "UPDATE venue_nodes AS light SET focus_id = ?1
         WHERE id = ?2 AND (?1 IS NULL OR EXISTS (
             SELECT 1 FROM venue_nodes point
             WHERE point.id = ?1 AND point.venue_id = light.venue_id
               AND point.role = 'focus_point'))",
    )
    .bind(focus)
    .bind(node_id)
    .execute(&mut *access.connection())
    .await
    .map_err(|e| format!("Failed to focus a light: {e}"))?;
    if set.rows_affected() == 0 {
        return Err(format!(
            "`{node_id}` cannot be aimed at {focus:?}: it is not a focus point of this venue"
        ));
    }
    Ok(())
}

/// Only a light and a truss can be on a geometry of their parent, which is all
/// an MVR can say. Asked once a write is whole, because a role comes after the
/// row that has it.
pub async fn check_geometry_links(access: &mut VenueAccess<'_, Write>) -> Result<(), String> {
    let venue_id = access.venue_id().to_owned();
    let astray: Option<String> = sqlx::query_scalar(
        "SELECT id FROM venue_nodes
         WHERE venue_id = ? AND parent_geometry IS NOT NULL
           AND kind <> 'fixture' AND role IS NOT 'truss'
         LIMIT 1",
    )
    .bind(venue_id)
    .fetch_optional(&mut *access.connection())
    .await
    .map_err(|e| format!("Failed to check what hangs from parts of lights: {e}"))?;
    match astray {
        Some(id) => Err(format!(
            "`{id}` cannot hang from a part of a light: only a light or a truss can"
        )),
        None => Ok(()),
    }
}

pub async fn delete_constraint(
    access: &mut VenueAccess<'_, Write>,
    node_id: &str,
    my_socket: &str,
) -> Result<(), String> {
    deletes::delete_where(
        access.connection(),
        "venue_constraints",
        "node_id = ? AND my_socket = ?",
        &[node_id, my_socket],
    )
    .await
    .map_err(|e| format!("Failed to remove venue constraint: {e}"))?;
    rig_changed();
    Ok(())
}

/// Move a node to a new place. One statement: a node has exactly one
/// placement, and there is no moment between two writes where it has none.
pub async fn set_placement(
    access: &mut VenueAccess<'_, Write>,
    node_id: &str,
    placement: &Edge,
) -> Result<(), String> {
    let venue_id = access.venue_id().to_owned();
    let (parent, my_socket, their_socket, roll, transform, geometry, sibling_order) =
        placement_binds(Some(placement));
    sqlx::query(
        "UPDATE venue_nodes
         SET parent_id = ?, my_socket = ?, their_socket = ?, roll = ?, transform = ?,
             parent_geometry = ?, sibling_order = ?
         WHERE id = ? AND venue_id = ?",
    )
    .bind(parent)
    .bind(my_socket)
    .bind(their_socket)
    .bind(roll)
    .bind(transform)
    .bind(geometry)
    .bind(sibling_order)
    .bind(node_id)
    .bind(venue_id)
    .execute(&mut *access.connection())
    .await
    .map_err(|e| format!("Failed to place venue node: {e}"))?;
    rig_changed();
    Ok(())
}

/// Record a far end, replacing whatever check that socket already carried.
///
/// One statement, because `(node_id, my_socket)` is unique: a socket has one
/// far end or none, and an insert-then-delete would be two states that is
/// false in. The row a socket already has keeps its id; a new one gets its
/// own.
///
/// Admission is [`luma_scene::venue::VenueGraph::constrain`]'s, upstream of
/// here, exactly as it is for [`set_placement`]: this layer writes rows the
/// caller has already had admitted against the solved graph.
pub async fn upsert_constraint(
    access: &mut VenueAccess<'_, Write>,
    node_id: &str,
    my_socket: &str,
    target_node: &str,
    target_socket: &str,
) -> Result<(), String> {
    let principal = access.principal().to_owned();
    let venue_id = access.venue_id().to_owned();
    sqlx::query(
        "INSERT INTO venue_constraints
             (id, node_id, uid, venue_id, my_socket, target_node, target_socket)
         VALUES (?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT(node_id, my_socket) DO UPDATE SET
             uid = excluded.uid,
             venue_id = excluded.venue_id,
             target_node = excluded.target_node,
             target_socket = excluded.target_socket",
    )
    .bind(Uuid::new_v4().to_string())
    .bind(node_id)
    .bind(principal)
    .bind(venue_id)
    .bind(my_socket)
    .bind(target_node)
    .bind(target_socket)
    .execute(&mut *access.connection())
    .await
    .map_err(|e| format!("Failed to record venue constraint: {e}"))?;
    rig_changed();
    Ok(())
}

/// Merge parameters into a node. A `None` value clears the key, so "unset the
/// trim" and "set the trim" are the same call rather than two. A key the node
/// already has keeps its row; a new one gets a row with its own id.
pub async fn set_params(
    access: &mut VenueAccess<'_, Write>,
    node_id: &str,
    params: &BTreeMap<String, Option<f64>>,
) -> Result<(), String> {
    let principal = access.principal().to_owned();
    let venue_id = access.venue_id().to_owned();
    for (key, value) in params {
        match value {
            Some(value) if value.is_finite() => {
                sqlx::query(
                    "INSERT INTO venue_node_params (id, node_id, uid, venue_id, key, value)
                     VALUES (?, ?, ?, ?, ?, ?)
                     ON CONFLICT(node_id, key) DO UPDATE SET
                         uid = excluded.uid,
                         venue_id = excluded.venue_id,
                         value = excluded.value",
                )
                .bind(Uuid::new_v4().to_string())
                .bind(node_id)
                .bind(principal.clone())
                .bind(venue_id.clone())
                .bind(key)
                .bind(value)
                .execute(&mut *access.connection())
                .await
                .map_err(|e| format!("Failed to set venue node param: {e}"))?;
            }
            // A non-finite value is a cleared key, not a stored NaN: NaN in a
            // transform poisons every descendant's pose.
            _ => {
                deletes::delete_where(
                    access.connection(),
                    "venue_node_params",
                    "node_id = ? AND key = ?",
                    &[node_id, key.as_str()],
                )
                .await
                .map_err(|e| format!("Failed to clear venue node param: {e}"))?;
            }
        }
    }
    rig_changed();
    Ok(())
}

/// Rename a node. `None` clears the label back to the default the UI derives.
pub async fn set_label(
    access: &mut VenueAccess<'_, Write>,
    node_id: &str,
    label: Option<&str>,
) -> Result<(), String> {
    sqlx::query("UPDATE venue_nodes SET label = ? WHERE id = ?")
        .bind(label)
        .bind(node_id)
        .execute(&mut *access.connection())
        .await
        .map_err(|e| format!("Failed to rename venue node: {e}"))?;
    // A light's node and its patch row are one fixture with one name.
    let venue_id = access.venue_id().to_owned();
    sqlx::query("UPDATE fixtures SET label = ? WHERE id = ? AND venue_id = ?")
        .bind(label)
        .bind(node_id)
        .bind(venue_id)
        .execute(&mut *access.connection())
        .await
        .map_err(|e| format!("Failed to rename the patched fixture: {e}"))?;
    rig_changed();
    Ok(())
}

/// Delete the named nodes, and everything hanging off each row.
///
/// The caller passes the whole subtree it means to remove, because which nodes
/// those are is the graph's question, not SQL's — and because a light's patch
/// row has to go with its node, which only the caller can do
/// ([`crate::services::fixture_create::delete`]). Children go before their
/// parent, so each delete is its own row in the upload queue rather than a
/// cascade. A node's params and constraints go with it ([`deletes`]).
pub async fn delete_nodes(
    access: &mut VenueAccess<'_, Write>,
    ids: &[String],
) -> Result<(), String> {
    release_focus(access, ids).await?;
    for id in ids.iter().rev() {
        deletes::delete_where(access.connection(), "venue_nodes", "id = ?", &[id.as_str()])
            .await
            .map_err(|e| format!("Failed to delete venue node: {e}"))?;
    }
    rig_changed();
    Ok(())
}

/// The lights aimed at these points stay, aimed at nothing.
///
/// The server does the same when the points' deletes arrive, so this is not
/// uploaded. An upload would be an edit of each light as this device last saw
/// it: refused with everything sent beside it where another device has deleted
/// the light, and undoing that device's work where it has aimed it elsewhere.
async fn release_focus(
    access: &mut VenueAccess<'_, Write>,
    points: &[String],
) -> Result<(), String> {
    let connection = access.connection();
    triggers::local_only(connection).await?;
    let released: Vec<String> = sqlx::query_scalar(
        "UPDATE venue_nodes SET focus_id = NULL
         WHERE focus_id IN (SELECT value FROM json_each(?)) RETURNING id",
    )
    .bind(serde_json::json!(points).to_string())
    .fetch_all(&mut *connection)
    .await
    .map_err(|e| format!("Failed to release a focus point: {e}"))?;
    triggers::uploading(connection).await?;
    triggers::leave_to_server(connection, "venue_nodes", &released).await
}

/// Which of `ids` belong to this venue. The guard on every id a caller hands
/// in: `VenueAccess` admits one venue, and a node id is not proof of anything.
pub async fn nodes_in_venue(
    access: &mut impl AuthorizedVenue,
    ids: &[String],
) -> Result<Vec<String>, String> {
    let venue_id = access.venue_id().to_string();
    let mut found = Vec::new();
    for id in ids {
        let exists: Option<String> =
            sqlx::query_scalar("SELECT id FROM venue_nodes WHERE id = ? AND venue_id = ?")
                .bind(id)
                .bind(&venue_id)
                .fetch_optional(&mut *access.connection())
                .await
                .map_err(|e| format!("Failed to check venue node: {e}"))?;
        if let Some(id) = exists {
            found.push(id);
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::local::venue_access::VenueResource;
    use crate::test_support::TEST_OWNER;

    /// Only the delete of a focus point is sent, since the server releases its
    /// lights, and they are read again in case it does not. Aiming one by hand
    /// after it is an edit like any other.
    #[tokio::test]
    async fn deleting_a_focus_point_uploads_nothing_of_its_lights() {
        let directory = tempfile::tempdir().unwrap();
        let (_db, connections) = crate::database::local::database::open_app_db_at(directory.path())
            .await
            .unwrap();
        let pool = connections.sql();
        crate::database::local::auth::arm_write_admission(pool, Some(TEST_OWNER))
            .await
            .unwrap();
        sqlx::query("INSERT INTO venues (id, uid, name) VALUES ('v', ?, 'Hall')")
            .bind(TEST_OWNER)
            .execute(pool)
            .await
            .unwrap();
        sqlx::raw_sql(
            "INSERT INTO venue_nodes (id, venue_id, kind) VALUES ('root', 'v', 'venue');
             INSERT INTO venue_nodes (id, venue_id, kind, parent_id, transform, role)
             VALUES ('point', 'v', 'piece', 'root', '[0,0,0,0,0,0,1]', 'focus_point'),
                    ('other', 'v', 'piece', 'root', '[0,0,0,0,0,0,1]', 'focus_point');
             INSERT INTO venue_nodes (id, venue_id, kind, parent_id, transform, focus_id)
             VALUES ('key', 'v', 'fixture', 'root', '[0,0,0,0,0,0,1]', 'point'),
                    ('fill', 'v', 'fixture', 'root', '[0,0,0,0,0,0,1]', 'other');
             DELETE FROM ps_crud;
             DELETE FROM ps_updated_rows;",
        )
        .execute(pool)
        .await
        .unwrap();

        let mut access = VenueAccess::<Write>::write(pool, VenueResource::Venue("v"))
            .await
            .unwrap();
        delete_nodes(&mut access, &["point".to_owned()])
            .await
            .unwrap();
        set_focus(&mut access, "key", Some("other")).await.unwrap();
        set_focus(&mut access, "key", None).await.unwrap();
        access.commit().await.unwrap();

        let sent: Vec<(String, String, Option<String>)> = sqlx::query_as(
            "SELECT data ->> 'op', data ->> 'id', data -> 'data' -> 'focus_id'
             FROM ps_crud ORDER BY id",
        )
        .fetch_all(pool)
        .await
        .unwrap();
        let edit = |focus: &str| ("PATCH".to_owned(), "key".to_owned(), Some(focus.to_owned()));
        assert_eq!(
            sent,
            [
                ("DELETE".into(), "point".into(), None),
                edit("\"other\""),
                edit("null"),
            ]
        );

        // Alone, the delete leaves the light to the next checkpoint.
        sqlx::raw_sql("DELETE FROM ps_crud; DELETE FROM ps_updated_rows;")
            .execute(pool)
            .await
            .unwrap();
        let mut access = VenueAccess::<Write>::write(pool, VenueResource::Venue("v"))
            .await
            .unwrap();
        delete_nodes(&mut access, &["other".to_owned()])
            .await
            .unwrap();
        access.commit().await.unwrap();
        let read_again: Vec<String> =
            sqlx::query_scalar("SELECT row_id FROM ps_updated_rows ORDER BY row_id")
                .fetch_all(pool)
                .await
                .unwrap();
        assert_eq!(read_again, ["fill", "other"]);
        let aimed: i64 =
            sqlx::query_scalar("SELECT count(*) FROM venue_nodes WHERE focus_id IS NOT NULL")
                .fetch_one(pool)
                .await
                .unwrap();
        assert_eq!(aimed, 0);
    }
}
