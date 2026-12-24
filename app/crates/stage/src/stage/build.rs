use std::collections::{HashMap, HashSet};

use luma_lib::models::venue_graph::ResolvedVenue;
use luma_scene::asset::AssetRef;
use luma_scene::catalog::VenueSockets;
use luma_scene::coords;
use luma_scene::sockets::ResolvedSocket;
use luma_scene::venue::{
    Attachment, Edge, LocalTransform, Node, NodeKind, NodeSockets as _, VenueGraph,
};

use luma_core::library::Rig;
use luma_render::frame::EditorObject;

use super::hand::{self, Hand, Holding, Room};

pub(crate) struct Build {
    pub(crate) venue_id: String,
    /// The graph as rows, so a socket has a name to be clicked by.
    pub(super) graph: VenueGraph,
    /// The graph solved, so a socket has a place to be clicked at.
    pub(super) solved: ResolvedVenue,
    /// Every node's frame and sockets, in the shape the snap search walks.
    pub(super) room: Room,
    pub(crate) hand: Hand,
    pub(super) sockets: VenueSockets,
    /// The selected node — a venue-graph id, not a render object.
    pub(crate) selected: Option<String>,
    /// Disclosure is local to this visit to the venue, independent of undo.
    pub(super) folded: HashSet<String>,
    /// The distribution the selection belongs to: every fixture of the same
    /// model chained on the same host face, ordered along it. Filled by the
    /// click that selected a member, emptied with the selection — the card
    /// edits the row as one thing when there is more than one of them.
    pub(crate) distribution: Vec<String>,
    /// The layout the row's controls re-run `distribute` with. Client state,
    /// not read back from the graph: the graph stores stations, not the rule
    /// that produced them.
    pub(crate) distribution_layout: luma_scene::distribute::Layout,
    /// The graph as the library last answered it — the undo stack's currency.
    /// Kept beside `graph` (its parsed form) because restoring means sending
    /// rows back, and re-deriving rows from a parsed graph would be a second
    /// spelling of the same table.
    pub(super) rows: luma_lib::models::venue_graph::VenueGraphRows,
    /// The patch as the library last answered it, beside `rows`: a verb that
    /// deletes lights is undone by bringing their patch rows back too.
    pub(super) patch: Vec<luma_lib::models::fixtures::PatchedFixture>,
    /// Snapshots a structural verb replaced, oldest first.
    pub(super) undo: Vec<Snapshot>,
    pub(super) redo: Vec<Snapshot>,
    /// A verb that has not come back yet. Placement is idempotent per gesture,
    /// so a second release while one is in flight is dropped rather than
    /// queued.
    pub(crate) committing: bool,
    pub(super) param_scrub: Option<ParamScrub>,
    pub(super) reshaping: Option<super::audience::Reshaping>,
    /// Which of pan and tilt each fixture drives itself, by fixture id.
    pub(super) moves: HashMap<String, [bool; 2]>,
}

fn moves(rig: &Rig) -> HashMap<String, [bool; 2]> {
    rig.fixtures
        .iter()
        .filter_map(|fixture| {
            let definition = rig.definitions.get(&fixture.fixture_path)?;
            let mode = definition
                .modes
                .iter()
                .find(|mode| mode.name == fixture.mode_name)?;
            Some((fixture.id.clone(), definition.moves(mode)))
        })
        .collect()
}

/// A scrub fires on every pointer move, faster than a write and re-read
/// return. Writes go one at a time, each after the last one's re-read, and
/// only the newest value waits. Sent in parallel, they landed out of order
/// and the control jumped between old values.
pub(super) struct ParamScrub {
    pub(super) node: String,
    /// Nodes that lose their own `key` with the next write.
    pub(super) under: Vec<String>,
    pub(super) key: String,
    pub(super) value: f64,
    pub(super) queued: bool,
    /// The graph before the first write: the whole scrub is one undo step.
    pub(super) snapshot: Snapshot,
    pub(super) wrote: bool,
}

#[derive(Clone)]
pub(crate) struct Snapshot {
    pub(super) rows: luma_lib::models::venue_graph::VenueGraphRows,
    pub(super) patch: Vec<luma_lib::models::fixtures::PatchedFixture>,
}

impl Build {
    /// Returns `None` for a venue whose rows will not form a graph — a state
    /// the resolver already refuses to produce, so it is a corrupt read rather
    /// than an empty room.
    pub(crate) fn new(venue_id: &str, rig: &Rig, sockets: VenueSockets) -> Option<Self> {
        let graph = rig.rows.to_graph()?;
        let room = Room::new(&graph, &sockets, poses(&rig.venue));
        Some(Self {
            venue_id: venue_id.to_string(),
            graph,
            solved: rig.venue.clone(),
            room,
            hand: Hand::default(),
            sockets,
            selected: None,
            folded: Default::default(),
            distribution: Vec::new(),
            distribution_layout: luma_scene::distribute::Layout::Even,
            rows: rig.rows.clone(),
            patch: rig.fixtures.clone(),
            undo: Vec::new(),
            redo: Vec::new(),
            committing: false,
            param_scrub: None,
            reshaping: None,
            moves: moves(rig),
        })
    }

    /// A node's parameter as it is about to be: a scrub in flight shows the
    /// value asked for, not the graph's.
    pub(super) fn param(&self, node: &str, key: &str, default: f64) -> f64 {
        self.said(node, key).unwrap_or(default)
    }

    /// What a node says for `key`, the value being scrubbed included.
    pub(super) fn said(&self, node: &str, key: &str) -> Option<f64> {
        self.param_scrub
            .as_ref()
            .filter(|scrub| scrub.node == node && scrub.key == key)
            .map(|scrub| scrub.value)
            .or_else(|| self.graph.node(node)?.params.lookup(key))
    }

    /// A verb's report carries the whole solved venue for exactly this: an
    /// edit moves everything bolted to what it touched, so the answer to
    /// "where is everything now" is a property of the graph, not of the node
    /// that changed.
    pub(crate) fn adopt(&mut self, rig: &Rig) {
        let Some(graph) = rig.rows.to_graph() else {
            return;
        };
        self.room = Room::new(&graph, &self.sockets, poses(&rig.venue));
        self.folded.retain(|id| graph.node(id).is_some());
        self.graph = graph;
        self.solved = rig.venue.clone();
        self.rows = rig.rows.clone();
        self.patch = rig.fixtures.clone();
        self.moves = moves(rig);
        self.reshaping = None;
        if self
            .selected
            .as_ref()
            .is_some_and(|id| self.graph.node(id).is_none())
        {
            self.selected = None;
        }
        // The row being fitted is measured against the *room* — how long the
        // host face is — so a room that changed under it is a preview that is
        // now about a face that no longer exists at that length. Re-solved
        // here rather than by whoever adopted, because "extend the host, then
        // look again" is one gesture and the caller that had to remember the
        // second half would be the caller that forgot it: the extend the
        // popover offers did exactly that, and the refusal never went away.
        self.repreview();
    }

    /// Reaches into whichever state is holding it, because the definition may
    /// land after the operator has already carried the fixture onto a face —
    /// the read is async and the hand does not wait for it.
    pub(crate) fn set_fixture_facts(
        &mut self,
        mode: Option<String>,
        width: f64,
        body: Option<[f64; 3]>,
    ) {
        let what = match &mut self.hand {
            Hand::Placing(held) => &mut held.what,
            Hand::Configuring(row) => &mut row.what,
            Hand::Idle | Hand::Choosing(_) | Hand::Extending(_) | Hand::Drawing(_) => return,
        };
        if let Holding::Fixture {
            mode: slot,
            width_m,
            dims,
            ..
        } = what
        {
            *slot = mode;
            *width_m = width;
            *dims = body;
        }
    }

    /// The preview and the commit share both halves of the arithmetic —
    /// [`luma_scene::face::host_face`] for how long the face is, and
    /// [`luma_scene::distribute::offsets`] for where the bodies land — so a
    /// row that previews as fitting cannot come back refused, and the
    /// "Extend to X m" the popover offers is the number the backend would
    /// have quoted. Called after every edit to a count or a layout; it is
    /// pure arithmetic over data already in memory, which is what makes
    /// re-solving on every keystroke the cheap option rather than the
    /// careful one.
    pub(crate) fn repreview(&mut self) {
        let Hand::Configuring(row) = &self.hand else {
            return;
        };
        let Some((face, pose)) = self
            .graph
            .node(&row.host_node)
            .and_then(|node| luma_scene::face::host_face(&self.sockets, node, &row.host_socket))
            .zip(self.room.pose(&row.host_node))
        else {
            return;
        };
        let Holding::Fixture { width_m, .. } = row.what else {
            return;
        };
        let solved = luma_scene::distribute::offsets(face.feature, row.layout, row.count, width_m)
            .map(|stations| {
                stations
                    .into_iter()
                    .map(|u| station_pose(&face.socket, pose, u))
                    .collect()
            });
        if let Hand::Configuring(row) = &mut self.hand {
            row.preview = solved;
        }
    }

    /// Duplicate lands the copy by its existing socket on a new host, which
    /// an audience area has no use for.
    pub(super) fn can_duplicate(&self, id: &str) -> bool {
        !self.is_audience(id) && self.graph.edge(id).and_then(|edge| edge.mate()).is_some()
    }

    /// What a person reads for a node. A group nobody named, or a model, is
    /// told from the others by the start of its id.
    pub(crate) fn label_of(&self, id: &str) -> String {
        let Some(node) = self.graph.node(id) else {
            return id.to_string();
        };
        if node.kind == NodeKind::Venue {
            return "venue".to_string();
        }
        if let Some(label) = &node.label {
            return label.clone();
        }
        let what = match (node.kind, node.catalog_ref.as_deref()) {
            (NodeKind::Fixture, _) => "Fixture",
            (NodeKind::Layer, _) => "Layer",
            (_, None) => "Group",
            (_, Some(name)) if !matches!(node.asset(), Some(AssetRef::Model(_))) => {
                return name.to_owned();
            }
            _ => "Model",
        };
        format!("{what} {}", id.chars().take(8).collect::<String>())
    }

    pub(crate) fn held_sockets(&self) -> Vec<luma_scene::sockets::ResolvedSocket> {
        let Some(held) = self.hand.held() else {
            return Vec::new();
        };
        match &held.what {
            Holding::Piece {
                catalog_ref,
                params,
                kind,
                ..
            } => self.sockets.sockets(&luma_scene::venue::Node {
                id: hand::GHOST_NODE.to_string(),
                kind: *kind,
                catalog_ref: Some(catalog_ref.clone()),
                label: None,
                params: params.clone().into_iter().collect(),
            }),
            Holding::Duplicate { root, .. } => self
                .graph
                .node(root)
                .map(|node| self.sockets.sockets(node))
                .unwrap_or_default(),
            // A light's clamp stands off its housing, so the ghost has to ask
            // the supply for it exactly as the commit will — a preview that
            // hangs by the origin previews a placement that will not happen.
            // A held light is the bundle path it was picked from.
            Holding::Fixture { path, .. } => self.sockets.sockets(&luma_scene::venue::Node {
                id: hand::GHOST_NODE.to_string(),
                kind: luma_scene::venue::NodeKind::Fixture,
                catalog_ref: Some(path.clone()),
                label: None,
                params: luma_scene::venue::Params::default(),
            }),
        }
    }

    /// The room itself, its size when it has one (`[width, depth, height]`
    /// in metres), and how light its walls are painted.
    pub(crate) fn room(&self) -> (&str, Option<[f64; 3]>, f32) {
        let root = self.graph.root();
        let params = self.graph.node(root).map(|node| &node.params);
        (
            root,
            params.and_then(luma_scene::venue::room_size),
            params.map_or(luma_scene::venue::WALL_SHADE, luma_scene::venue::wall_shade),
        )
    }

    pub(super) fn run_ghost(&self) -> Option<(luma_scene::truss::Procedural, glam::DMat4)> {
        let run = self.hand.extending()?;
        let socket = self.room.socket(&run.from_node, &run.from_socket)?;
        let pose = self.room.pose(&run.from_node)?;
        #[allow(clippy::cast_possible_truncation)]
        let params = luma_scene::truss::Procedural::Truss {
            span: run.length_m as f32,
        };
        let held = luma_scene::catalog::procedural_sockets(params);
        let end = held.iter().find(|s| s.name == "end_a")?;
        Some((
            params,
            luma_scene::venue::place_on(
                pose,
                socket,
                end,
                NodeKind::Run,
                luma_scene::venue::SurfacePlacement::FLUSH,
            ),
        ))
    }

    pub(crate) fn run_refused(&self) -> Option<String> {
        let run = self.hand.extending()?;
        run.refused().or_else(|| {
            let (params, world) = self.run_ghost()?;
            self.room.refusal(
                Some(luma_scene::catalog::procedural_bounds(params)),
                world,
                &[Some(run.from_node.as_str())],
            )
        })
    }

    /// `None` — a fixture, an unfetched definition — collides with nothing.
    pub(super) fn held_bounds(&self) -> Option<luma_scene::aabb::DAabb> {
        let held = self.hand.held()?;
        match &held.what {
            Holding::Piece {
                catalog_ref,
                params,
                kind,
                ..
            } => self.sockets.bounds(&luma_scene::venue::Node {
                id: hand::GHOST_NODE.to_string(),
                kind: *kind,
                catalog_ref: Some(catalog_ref.clone()),
                label: None,
                params: params.clone().into_iter().collect(),
            }),
            Holding::Duplicate { root, .. } => self.room.bounds_of(root),
            // A held light collides by its housing box once the definition
            // has said how big that is — which is what stops a bar being
            // pushed through the gaps in a lattice the mesh raycast sees
            // straight through. Symmetric about the clamp: close enough for a
            // housing, and it needs no axis convention.
            Holding::Fixture {
                dims: Some(dims), ..
            } => {
                let half = glam::DVec3::new(dims[0], dims[1].max(dims[2]), dims[2]) * 0.5;
                Some(luma_scene::aabb::DAabb {
                    min: -half,
                    max: half,
                })
            }
            Holding::Fixture { .. } => None,
        }
    }

    /// Derived, never stored: the graph keeps stations, and "the row" is a
    /// reading of them, so there is no row id to go stale when a fixture is
    /// deleted by hand. `path_of` answers a node's definition key; it is a
    /// closure because the scene that knows it lives beside this state, not
    /// in it.
    pub(crate) fn distribution_of(
        &self,
        node: &str,
        path_of: &dyn Fn(&str) -> Option<String>,
    ) -> Vec<String> {
        let Some(path) = path_of(node) else {
            return Vec::new();
        };
        // A Hue light is one lamp of the room, never one of a run: a row
        // has a count and a spacing, and a lamp is where it is. Lamps that
        // happen to stand on a line are still picked one at a time.
        if path == luma_lib::models::fixtures::HUE_LIGHT_PATH {
            return vec![node.to_owned()];
        }
        self.graph
            .row_of(node, |sibling| {
                path_of(&sibling.id).as_deref() == Some(path.as_str())
            })
            .into_iter()
            .map(|sibling| sibling.id.clone())
            .collect()
    }

    pub(crate) fn snapshot(&self) -> Snapshot {
        Snapshot {
            rows: self.rows.clone(),
            patch: self.patch.clone(),
        }
    }

    /// File a snapshot a verb just replaced, and drop the redo branch — a new
    /// edit after an undo is a new history.
    pub(crate) fn remember(&mut self, snapshot: Snapshot) {
        self.undo.push(snapshot);
        if self.undo.len() > UNDO_DEPTH {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    /// Burn both stacks: a restore was refused, so what they hold no longer
    /// matches the venue.
    pub(crate) fn forget_history(&mut self) {
        self.undo.clear();
        self.redo.clear();
    }

    /// The claim an `attach` makes, read back off the solved graph rather than
    /// off the gesture that asked for it: a test that asserted the readout it
    /// had just typed in would be restating a constant.
    pub(crate) fn relation_of(&self, node: &str) -> Option<String> {
        let edge = self.graph.edge(node)?;
        let host = self.label_of(&edge.parent);
        Some(match edge.mate() {
            Some(mate) => format!(
                "Edge: {} {} on {host} {}",
                self.label_of(node),
                mate.my_socket,
                mate.their_socket
            ),
            None => format!("Relative to {host}"),
        })
    }

    pub(crate) fn constraint_of(&self, node: &str) -> Option<String> {
        let check = self
            .solved
            .constraints
            .iter()
            .find(|check| check.node_id == node)?;
        Some(format!(
            "Constraint: {} {} meets {} {} — {}",
            self.label_of(node),
            check.my_socket,
            self.label_of(&check.target_node),
            check.target_socket,
            check.status
        ))
    }

    /// Pick a placed node with a ray in the socket layer's world space.
    pub(crate) fn room_pick(&self, origin: glam::DVec3, dir: glam::DVec3) -> Option<String> {
        self.room.pick(origin, dir)
    }

    /// A placed object's geometry bounds in the camera's world space.
    pub(crate) fn room_bounds(&self, node: &str) -> Option<luma_scene::Aabb> {
        let pose = self.room.pose(node)?;
        let bounds = self.room.bounds_of(node)?;
        Some(luma_scene::Aabb::from_points(
            bounds.as_aabb().corners().map(|corner| {
                luma_scene::coords::world_from_three(
                    pose.transform_point3(corner.as_dvec3()).as_vec3(),
                )
            }),
        ))
    }

    pub(crate) fn select(&mut self, node: Option<String>) {
        if let Some(id) = node.as_deref() {
            self.reveal(id);
        }
        if self.selected == node {
            return;
        }
        self.selected = node;
        // The row follows the selection: whoever expands it fills it back in.
        self.distribution.clear();
    }

    pub(crate) fn selected_view(&self) -> Option<SelectedView> {
        let node = self.selected.as_ref()?;

        let freedom = self.freedom_of(node);
        let family = self
            .graph
            .node(node)
            .and_then(Node::piece)
            .and_then(|piece| match piece.geometry {
                luma_scene::catalog::Geometry::Procedural(family) => Some(family),
                luma_scene::catalog::Geometry::Mesh { .. }
                | luma_scene::catalog::Geometry::Assembly(_) => None,
            });
        // A scrub in flight shows the value asked for, not the graph's.
        let scrubbed = |key: &str| {
            self.param_scrub
                .as_ref()
                .filter(|scrub| &scrub.node == node && scrub.key == key)
                .map(|scrub| scrub.value)
        };
        let param = |key: &str| {
            scrubbed(key).unwrap_or_else(|| {
                self.solved
                    .nodes
                    .iter()
                    .find(|n| &n.id == node)
                    .and_then(|n| n.params.get(key).copied())
                    .unwrap_or(0.0)
            })
        };
        Some(SelectedView {
            node: node.clone(),
            label: self.label_of(node),
            freedom,
            relation: self.relation_of(node),
            constraint: self.constraint_of(node),
            trim: param("trim"),
            // A mate's turn about the shared normal is not a node param: it
            // lives on the *edge*, in radians there and degrees on this sheet.
            turn: scrubbed("yaw")
                .or_else(|| Some(self.graph.edge(node)?.mate()?.roll))
                .map_or(0.0, |roll| roll.to_degrees().rem_euclid(360.0)),
            span: {
                let stored = scrubbed("span").or_else(|| {
                    self.solved
                        .nodes
                        .iter()
                        .find(|n| &n.id == node)
                        .and_then(|n| n.params.get("span").copied())
                });
                // A straight truss placed without an explicit span is at the
                // generator's default — the length is still its to change,
                // so the row shows the default rather than nothing.
                stored.or_else(|| {
                    (family == Some(luma_scene::catalog::Family::Truss))
                        .then(|| f64::from(luma_scene::catalog::DEFAULT_TRUSS_SPAN_M))
                })
            },
            angle: (family == Some(luma_scene::catalog::Family::Hinge)).then(|| {
                scrubbed("angle").unwrap_or_else(|| {
                    self.solved
                        .nodes
                        .iter()
                        .find(|n| &n.id == node)
                        .and_then(|n| n.params.get("angle").copied())
                        .unwrap_or(f64::from(luma_scene::catalog::DEFAULT_HINGE_ANGLE_DEG))
                })
            }),
            // A fixture's aim off its mount normal: radians in the graph,
            // degrees on this sheet, like `yaw`.
            // An axis the fixture drives itself is the show's to aim, not
            // the rigger's: a moving head has no hand-set tilt. One that was
            // given a lean anyway keeps the control that takes it off.
            aim: if self.graph.node(node).map(|n| n.kind)
                == Some(luma_scene::venue::NodeKind::Fixture)
            {
                let moves = self.moves.get(node).copied().unwrap_or_default();
                [0, 1].map(|axis| {
                    Some(param(luma_scene::venue::ANGLE_PARAMS[axis]).to_degrees())
                        .filter(|degrees| !moves[axis] || *degrees != 0.0)
                })
            } else {
                [None; 2]
            },
            roll_step: self
                .graph
                .edge(node)
                .and_then(|edge| self.host_socket(edge))
                .map_or(5.0, |host| match host.roll {
                    luma_scene::sockets::RollFreedom::Steps(degrees) => degrees,
                    _ => 5.0,
                }),
            joint: self.graph.edge(node).and_then(|edge| {
                self.room
                    .socket_world(&edge.parent, &edge.mate()?.their_socket)
            }),
        })
    }

    pub(super) fn surface_below(&self, node: &str) -> Option<(String, f64)> {
        let mate = self.graph.edge(node)?.mate()?;
        let point = self.room.socket_world(node, &mate.my_socket)?;
        self.room.surface_below(point, &self.graph.subtree(node))
    }

    /// The socket `edge` is bolted to, or `None` where there is no joint.
    pub(super) fn host_socket(&self, edge: &Edge) -> Option<&ResolvedSocket> {
        self.room.socket(&edge.parent, &edge.mate()?.their_socket)
    }

    /// What the transform-held nodes among `moved` carry, so that a drag shows
    /// it moving with them.
    pub(crate) fn carried_by(&self, moved: &[EditorObject]) -> Vec<EditorObject> {
        moved
            .iter()
            .map(|object| match object {
                EditorObject::Fixture(id) | EditorObject::StagePiece(id) => id,
            })
            .filter(|id| {
                self.graph
                    .edge(id)
                    .is_some_and(|edge| edge.mate().is_none())
            })
            // The subtree leads with the node itself.
            .flat_map(|id| self.graph.subtree(id).into_iter().skip(1))
            .filter_map(|id| {
                Some(match self.graph.node(&id)?.kind {
                    NodeKind::Fixture => EditorObject::Fixture(id),
                    _ => EditorObject::StagePiece(id),
                })
            })
            .collect()
    }

    /// The frame what hangs on `node` is measured from. A light is drawn
    /// turned to its aim, which what it carries does not follow.
    pub(super) fn mount(&self, node: &str) -> Option<glam::DMat4> {
        Some(self.graph.node(node)?.mount(self.room.pose(node)?))
    }

    /// What `edge` is measured from: the parent's mount, or the part of the
    /// parent it names.
    pub(super) fn held_by(&self, edge: &Edge) -> Option<glam::DMat4> {
        let mount = self.mount(&edge.parent)?;
        let parent = self.graph.node(&edge.parent)?;
        Some(luma_scene::venue::hold(&self.sockets, parent, mount, &edge.attachment).frame)
    }

    /// Where a transform-held node hangs from its parent once a drag has left
    /// it `drawn` there; `None` if it has not moved.
    ///
    /// A light is drawn turned to its aim while its transform places its
    /// mount, so what carries over to the stored transform is the drag, not
    /// the drawn pose.
    pub(super) fn moved_transform(&self, node: &str, drawn: glam::DMat4) -> Option<LocalTransform> {
        let edge = self.graph.edge(node)?;
        let Attachment::Free { at: stored, .. } = &edge.attachment else {
            return None;
        };
        let parent = self.held_by(edge)?;
        let was = parent * stored.matrix();
        let now = drawn * self.room.pose(node)?.inverse() * was;
        // The drawn pose went through `f32`: a click on a handle is not a move.
        if now.abs_diff_eq(was, 1e-4) {
            return None;
        }
        LocalTransform::between(parent, now).ok()
    }

    pub(crate) fn gizmo_space(&self, node: &str) -> Option<luma_scene::gizmo::GizmoSpace> {
        // An audience area has handles of its own.
        if self.is_audience(node) {
            return None;
        }
        let edge = self.graph.edge(node)?;
        let parent = self.held_by(edge)?;
        // The widget's axes: `normal` up, `tangent` across, both in the
        // parent's frame.
        let basis = |tangent: glam::DVec3, normal: glam::DVec3| {
            let world = |v| coords::world_from_three(parent.transform_vector3(v).as_vec3());
            let normal = world(normal).normalize();
            let tangent = world(tangent);
            let u = (tangent - normal * tangent.dot(normal)).normalize();
            glam::Quat::from_mat3(&glam::Mat3::from_cols(u, normal.cross(u), normal))
        };
        // Held by a transform, it goes anywhere, along its parent's own axes.
        if edge.mate().is_none() {
            return Some(luma_scene::gizmo::GizmoSpace {
                basis: basis(glam::DVec3::X, glam::DVec3::Y),
                ..Default::default()
            });
        }
        let fixture = self.graph.node(node)?.kind == luma_scene::venue::NodeKind::Fixture;
        let freedom = self.freedom_of(node);
        // A light on a face belongs to its row, which the row's own controls
        // lay out; one standing on the venue's floor is where it was put.
        if !matches!(freedom, Freedom::Free | Freedom::Slide)
            || (fixture && freedom != Freedom::Free)
        {
            return None;
        }
        let host = self.host_socket(edge)?;
        let procedural = self
            .graph
            .node(node)
            .and_then(Node::piece)
            .is_some_and(|piece| {
                matches!(piece.geometry, luma_scene::catalog::Geometry::Procedural(_))
            });
        Some(luma_scene::gizmo::GizmoSpace {
            basis: basis(host.tangent, host.normal),
            translation: [true, true, freedom == Freedom::Free && procedural],
            rotation: [
                false,
                false,
                host.roll != luma_scene::sockets::RollFreedom::Fixed,
            ],
        })
    }

    /// Wider than what is drawn (see [`Build::socket_marked`]): while a piece
    /// is in the air every candidate joint has a pixel, because that is how
    /// aiming works, but only the one the ghost is stuck to is painted.
    pub(crate) fn socket_shown(&self, node: &str) -> bool {
        match &self.hand {
            Hand::Placing(_) | Hand::Extending(_) => true,
            Hand::Choosing(_) | Hand::Configuring(_) | Hand::Drawing(_) => false,
            Hand::Idle => self.selected.as_deref() == Some(node),
        }
    }

    pub(crate) fn latched_at(&self, node: &str, socket: &str) -> bool {
        self.hand
            .held()
            .and_then(|held| held.latched.as_ref())
            .is_some_and(|m| m.host_id.as_deref() == Some(node) && m.host_socket == socket)
    }

    /// One mark while a piece is in the air, and it is the joint the ghost has
    /// taken hold of. The alternative — every open socket lit at once — is a
    /// field of dots the eye has to search and the pointer has to dodge, and
    /// it says nothing the ghost is not already saying. At rest the selected
    /// piece keeps its ends, because that is where a run is begun.
    pub(crate) fn socket_marked(&self, node: &str, socket: &str) -> bool {
        match &self.hand {
            Hand::Placing(_) => self.latched_at(node, socket),
            _ => self.socket_shown(node),
        }
    }

    /// One reading of the joint, not a table: a socket already carries its own
    /// roll freedom, and a surface joint is the only kind whose child is free
    /// to be picked up and put down somewhere else.
    pub(crate) fn freedom_of(&self, node: &str) -> Freedom {
        // The root, a node held by a transform, or a joint whose host socket is
        // gone: no joint to move it about.
        let Some(edge) = self.graph.edge(node) else {
            return Freedom::Bolted;
        };
        let Some(host) = self.host_socket(edge) else {
            return Freedom::Bolted;
        };
        match (host.socket_type.kind(), host.roll) {
            (luma_scene::sockets::SocketKind::Surface, _) if edge.parent == self.room.root() => {
                Freedom::Free
            }
            (luma_scene::sockets::SocketKind::Surface, _) => Freedom::Slide,
            (_, luma_scene::sockets::RollFreedom::Fixed) => Freedom::Bolted,
            _ => Freedom::Roll,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Freedom {
    /// Seated on the venue's own floor or grid; rig pieces may also change trim.
    Free,
    /// Seated on a piece's face: it moves over that face, and nowhere else.
    Slide,
    /// A joint with a roll: a clamp's yaw, a hinge's angle.
    Roll,
    /// A bolt circle with no freedom at all. Dragging it drags the run.
    Bolted,
}

/// Where one body of a row sits, `u` metres along the face from its middle.
///
/// The face's own frame, in the host's: tangent forward, normal up — which is
/// what makes "hanging under" and "standing on" the same call with a different
/// socket, exactly as [`luma_scene::face::HostFace`] describes.
fn station_pose(
    socket: &luma_scene::sockets::ResolvedSocket,
    host: glam::DMat4,
    u: f64,
) -> glam::DMat4 {
    let tangent = socket.tangent.normalize_or_zero();
    let normal = socket.normal.normalize_or_zero();
    let bitangent = normal.cross(tangent);
    let local = glam::DMat4::from_cols(
        tangent.extend(0.0),
        normal.extend(0.0),
        bitangent.extend(0.0),
        (socket.position + tangent * u).extend(1.0),
    );
    host * local
}

fn poses(solved: &ResolvedVenue) -> HashMap<String, glam::DMat4> {
    solved
        .nodes
        .iter()
        .filter(|node| node.array_index.is_none())
        .map(|node| {
            (
                node.id.clone(),
                coords::three_pose_from_data_d(node.position, node.rotation),
            )
        })
        .collect()
}

pub(crate) struct SelectedView {
    pub(crate) node: String,
    pub(crate) label: String,
    pub(crate) freedom: Freedom,
    pub(crate) relation: Option<String>,
    pub(crate) constraint: Option<String>,
    pub(crate) trim: f64,
    /// How far the joint is turned about its normal, in degrees.
    pub(crate) turn: f64,
    /// Not a freedom: a joint's freedom is how a piece may *move*, and a run's
    /// span is what it *is*. They are two rows because they answer two
    /// questions — a truss bolted at both ends has no freedom at all and is
    /// still the thing whose length the operator came here to change ("place
    /// it, then configure it inline").
    pub(crate) span: Option<f64>,
    /// A hinge's deflection, in degrees — its own "what it is" row.
    pub(crate) angle: Option<f64>,
    /// A fixture's `[pan, tilt]` aim off the surface it is mounted on, in
    /// degrees: `[0, 0]` shines straight out of that surface. `None` for an
    /// axis the fixture moves by itself, and for anything that is not one.
    pub(crate) aim: [Option<f64>; 2],
    /// The turn this joint's roll lands on, in degrees — `Steps(90)` for a
    /// corner on a bolt circle, `Steps(5)` for a rail at its post, a fine
    /// default for a free clamp. What the rotate buttons step by and the yaw
    /// scrub snaps to, read off the joint rather than restated per control.
    pub(crate) roll_step: f64,
    /// Where the joint is, in the socket layer's world — the host socket's
    /// position. Rotation happens *here*, so this is where the rotate
    /// controls sit; drawn anywhere else they claim a pivot the solver does
    /// not use.
    pub(crate) joint: Option<glam::DVec3>,
}

const UNDO_DEPTH: usize = 64;

#[cfg(test)]
pub(super) mod tests {
    use std::collections::HashMap;

    use luma_scene::venue::{Edge, LocalTransform, Node, NodeKind, Params, VenueGraph};

    use super::{Build, Room};

    /// `copy_plan` reads the graph and nothing else — the poses are the
    /// *renderer's* half of a duplicate, and the rows it plans are decided
    /// before anything is solved.
    pub(in crate::stage) fn build_of(graph: VenueGraph) -> Build {
        let sockets = luma_scene::catalog::VenueSockets::load(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../resources/meshes"),
            std::sync::Arc::new(luma_scene::catalog::NoFixtures),
        )
        .expect("the shipped meshes");
        Build {
            venue_id: "venue".into(),
            room: Room::new(&graph, &sockets, HashMap::new()),
            rows: luma_lib::models::venue_graph::VenueGraphRows::default(),
            undo: Vec::new(),
            redo: Vec::new(),
            graph,
            solved: luma_lib::models::venue_graph::ResolvedVenue::default(),
            hand: super::Hand::Idle,
            sockets,
            selected: None,
            folded: Default::default(),
            distribution: Vec::new(),
            distribution_layout: luma_scene::distribute::Layout::Even,
            committing: false,
            param_scrub: None,
            reshaping: None,
            moves: HashMap::new(),
            patch: Vec::new(),
        }
    }

    #[test]
    fn unnamed_groups_and_models_are_told_apart_and_other_names_are_kept() {
        use luma_scene::venue::LocalTransform;

        let mut graph = VenueGraph::new(Node {
            id: "venue".into(),
            kind: NodeKind::Venue,
            catalog_ref: None,
            label: None,
            params: Params::default(),
        });
        let model = format!("glb:{}", "a".repeat(64));
        let imported = |id: &str, catalog_ref: Option<&String>, label: Option<&str>| Node {
            catalog_ref: catalog_ref.cloned(),
            label: label.map(str::to_owned),
            ..piece(id, 0.0)
        };
        let (first, second) = (
            "b8418183-c17d-806b-aa33-4126dd742ac1",
            "57d0d4eb-836f-8c62-b641-d22f6c2f7b21",
        );
        for node in [
            imported(first, Some(&model), None),
            imported(second, Some(&model), None),
            imported("group-one", None, None),
            imported("named", None, Some("Truss Lights")),
            piece("native", 0.0),
        ] {
            graph.insert_placed(node, Edge::free("venue", LocalTransform::IDENTITY));
        }
        let build = build_of(graph);

        assert_ne!(build.label_of(first), build.label_of(second));
        assert!(!build.label_of(first).contains("glb:"));
        assert!(build.label_of("group-one").starts_with("Group "));
        assert_eq!(build.label_of("named"), "Truss Lights");
        assert_eq!(build.label_of("native"), "truss.straight");
    }

    #[test]
    fn a_truss_on_a_table_uses_the_tables_normal_and_cannot_lift_or_tilt() {
        use glam::{DMat4, Vec3};
        let mut graph = VenueGraph::new(Node {
            id: "venue".into(),
            kind: NodeKind::Venue,
            catalog_ref: None,
            label: None,
            params: Params::default(),
        });
        graph.insert_placed(
            Node {
                id: "table".into(),
                kind: NodeKind::Stage,
                catalog_ref: Some("stage_lab/stage_praticavel_2x1x1.glb".into()),
                label: None,
                params: Params::default(),
            },
            edge("venue", "bottom", luma_scene::venue::FLOOR_SOCKET, 0.0),
        );
        graph.insert_placed(piece("truss", 0.0), edge("table", "end_a", "top", 0.0));
        let mut build = build_of(graph);
        let tilted = DMat4::from_rotation_z(0.4);
        build.room = Room::new(
            &build.graph,
            &build.sockets,
            HashMap::from([
                ("venue".into(), DMat4::IDENTITY),
                ("table".into(), tilted),
                ("truss".into(), DMat4::IDENTITY),
            ]),
        );
        let space = build.gizmo_space("truss").unwrap();
        assert_eq!(space.translation, [true, true, false]);
        assert_eq!(space.rotation, [false, false, true]);
        let normal = luma_scene::coords::world_from_three(
            tilted.transform_vector3(glam::DVec3::Y).as_vec3(),
        );
        assert!((space.basis * Vec3::Z).abs_diff_eq(normal, 1e-5));
        let table = build.gizmo_space("table").unwrap();
        assert_eq!(table.translation, [true, true, false]);
        assert_eq!(table.rotation, [false, false, true]);
    }

    fn lit_venue() -> Build {
        lit_venue_at([-2.0, 3.0])
    }

    fn lit_venue_at(depths: [f64; 2]) -> Build {
        let mut graph = VenueGraph::new(Node {
            id: "venue".into(),
            kind: NodeKind::Venue,
            catalog_ref: None,
            label: None,
            params: Params::default(),
        });
        graph.insert_placed(
            piece("truss", 0.0),
            edge("venue", "end_a", luma_scene::venue::FLOOR_SOCKET, 0.0),
        );
        let clamp = luma_scene::catalog::fixture_clamp(0.0).name;
        let light = |id: &str, v: f64| {
            let mut params = params(1.0);
            params.set("v", v);
            Node {
                id: id.into(),
                kind: NodeKind::Fixture,
                catalog_ref: Some("lib:luma/mover".into()),
                label: None,
                params,
            }
        };
        graph.insert_placed(light("hung", 0.0), edge("truss", &clamp, "face_-y", 0.0));
        for (id, v) in [("near", depths[0]), ("far", depths[1])] {
            graph.insert_placed(
                light(id, v),
                edge("venue", &clamp, luma_scene::venue::FLOOR_SOCKET, 0.0),
            );
        }
        build_of(graph)
    }

    #[test]
    fn a_light_on_the_floor_moves_freely_and_one_on_a_truss_stays_in_its_row() {
        let mut build = lit_venue();
        build.room = Room::new(
            &build.graph,
            &build.sockets,
            HashMap::from([("venue".into(), glam::DMat4::IDENTITY)]),
        );
        let space = build.gizmo_space("near").expect("a floor light is movable");
        assert_eq!(space.translation, [true, true, false]);
        assert!(build.gizmo_space("hung").is_none());
    }

    #[test]
    fn hue_lights_on_one_line_are_not_a_row() {
        let build = lit_venue_at([1.0, 1.0]);
        let movers = |_: &str| Some("lib:luma/mover".to_string());
        assert_eq!(build.distribution_of("near", &movers).len(), 2);
        let lamps = |_: &str| Some(luma_lib::models::fixtures::HUE_LIGHT_PATH.to_string());
        assert_eq!(build.distribution_of("near", &lamps), ["near"]);
        assert_eq!(build.distribution_of("far", &lamps), ["far"]);
    }

    #[test]
    fn lights_at_different_depths_of_a_floor_are_not_one_row() {
        let build = lit_venue();
        let path_of = |_: &str| Some("lib:luma/mover".to_string());
        assert_eq!(build.distribution_of("near", &path_of), ["near"]);
        assert_eq!(build.distribution_of("far", &path_of), ["far"]);
    }

    fn params(u: f64) -> Params {
        let mut params = Params::default();
        params.set("u", u);
        params
    }

    pub(in crate::stage) fn piece(id: &str, u: f64) -> Node {
        Node {
            id: id.into(),
            kind: NodeKind::Piece,
            catalog_ref: Some("truss.straight".into()),
            label: None,
            params: params(u),
        }
    }

    #[test]
    fn a_node_held_by_a_transform_moves_in_its_parents_frame_and_keeps_its_aim() {
        use glam::{DMat4, DQuat, DVec3, Vec3};
        use luma_render::frame::EditorObject;

        let parent = DMat4::from_rotation_translation(
            DQuat::from_euler(glam::EulerRot::XYZ, 0.3, 0.9, -0.2),
            DVec3::new(2.0, 1.0, -3.0),
        );
        let stored = LocalTransform::new(DVec3::new(0.5, 1.0, 0.0), DQuat::from_rotation_z(0.4))
            .expect("rigid");
        // A light is drawn turned to its aim, off its mount.
        let aim = DMat4::from_rotation_x(0.9);
        let drawn = parent * stored.matrix() * aim;
        let mut graph = VenueGraph::new(Node {
            id: "venue".into(),
            kind: NodeKind::Venue,
            catalog_ref: None,
            label: None,
            params: Params::default(),
        });
        graph.insert_placed(
            piece("truss", 0.0),
            Edge::free("venue", LocalTransform::IDENTITY),
        );
        let mut light = piece("light", 0.0);
        light.kind = NodeKind::Fixture;
        graph.insert_placed(light, Edge::free("truss", stored));
        let mut build = build_of(graph);
        build.room = Room::new(
            &build.graph,
            &build.sockets,
            HashMap::from([
                ("venue".into(), DMat4::IDENTITY),
                ("truss".into(), parent),
                ("light".into(), drawn),
            ]),
        );

        assert!(!build.can_duplicate("light"));
        let space = build.gizmo_space("light").expect("movable");
        assert_eq!(space.translation, [true; 3]);
        assert_eq!(space.rotation, [true; 3]);
        for (widget, held) in [(Vec3::X, DVec3::X), (Vec3::Z, DVec3::Y)] {
            let held =
                luma_scene::coords::world_from_three(parent.transform_vector3(held).as_vec3());
            assert!((space.basis * widget).abs_diff_eq(held, 1e-5));
        }
        let truss = EditorObject::StagePiece("truss".into());
        let carried = EditorObject::Fixture("light".into());
        assert_eq!(build.carried_by(&[truss]), [carried.clone()]);
        assert!(build.carried_by(&[carried]).is_empty());

        assert_eq!(build.moved_transform("light", drawn), None);
        let drag = DMat4::from_rotation_translation(
            DQuat::from_rotation_y(0.7),
            DVec3::new(1.0, -0.5, 2.0),
        );
        let moved = build
            .moved_transform("light", drag * drawn)
            .expect("it moved");
        assert!((parent * moved.matrix()).abs_diff_eq(drag * parent * stored.matrix(), 1e-9));
    }

    /// What a light carries is measured from its mount, so it is dragged by as
    /// much as it would be if the light were not aimed. What is on a part of
    /// it is measured from that.
    #[test]
    fn what_an_aimed_light_carries_is_dragged_off_the_lights_mount() {
        use glam::{DMat4, DQuat, DVec3};
        use luma_scene::venue::Attachment;

        for geometry in [None, Some("Head".to_owned())] {
            let on = |at| Edge {
                attachment: Attachment::Free {
                    at,
                    geometry: geometry.clone(),
                },
                ..Edge::free("light", at)
            };
            let mut graph = VenueGraph::new(Node {
                id: "venue".into(),
                kind: NodeKind::Venue,
                catalog_ref: None,
                label: None,
                params: Params::default(),
            });
            let at = |x, turn| {
                LocalTransform::new(DVec3::new(x, 2.0, 0.0), DQuat::from_rotation_y(turn)).unwrap()
            };
            let mut light = piece("light", 0.0);
            light.kind = NodeKind::Fixture;
            light.params = Params::from_iter([("pan".into(), 0.4), ("tilt".into(), 0.9)]);
            graph.insert_placed(light, Edge::free("venue", at(1.0, 0.7)));
            graph.insert_placed(piece("flag", 0.0), on(at(0.5, -0.3)));
            let mut build = build_of(graph);
            let solved = luma_scene::venue::resolve(&build.graph, &build.sockets);
            let poses = solved.poses().map(|pose| (pose.node.clone(), pose.world));
            build.room = Room::new(&build.graph, &build.sockets, poses.collect());

            let drawn = solved.pose("flag").unwrap().world;
            assert_eq!(build.moved_transform("flag", drawn), None);
            let drag = DMat4::from_translation(DVec3::new(1.0, -0.5, 2.0));
            let moved = build.moved_transform("flag", drag * drawn).unwrap();
            build.graph.insert_placed(piece("flag", 0.0), on(moved));
            let after = luma_scene::venue::resolve(&build.graph, &build.sockets);
            assert!(
                after
                    .pose("flag")
                    .unwrap()
                    .world
                    .abs_diff_eq(drag * drawn, 1e-9)
            );
        }
    }

    pub(in crate::stage) fn edge(parent: &str, mine: &str, theirs: &str, roll: f64) -> Edge {
        Edge::mated(parent, mine, theirs, roll)
    }
}
