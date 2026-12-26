//! A venue is a **tree of relations**: every node stores its parent, how it is
//! attached to it ([`Attachment`]: a socket mate, or a transform in the
//! parent's frame) and its params, and no world pose. Poses exist only as the
//! output of [`resolve`], which is called on load and after every edit. Moving
//! a truss moves what is attached to it because there is nothing else it could
//! do.
//!
//! # Frame
//!
//! Everything here is the **socket layer's** frame — asset space, Y-up, `f64`
//! (see the crate docs). [`crate::coords`] is the one bridge out of it, and
//! [`NodePose::data_pose`] is the one place this module crosses.
//!
//! # What a node's pose *means*
//!
//! For a piece, [`NodePose::world`] is its mesh transform. For a **fixture** it
//! is the mount frame: beam = mount normal, so the pose a fixture carries is
//! the one its host socket gives it, turned into the same convention a stored
//! fixture row carried. That is why a fixture needs no rest-axis of its own.
//!
//! # Determinism
//!
//! Depth-first, children in sibling order. Two solves of the same graph
//! produce byte-identical poses.

use std::collections::{BTreeMap, BTreeSet};

use glam::{DMat3, DMat4, DQuat, DVec3};
use serde::{Deserialize, Serialize};

use crate::asset::AssetRef;
use crate::catalog::{Geometry, Piece};
use crate::coords;
use crate::definition::{Hold, LinkError};
use crate::sockets::{ResolvedSocket, RollFreedom, SocketKind, SocketMode, SocketType};

/// The closed alphabet of node kinds. A new set object is a [`NodeKind::Piece`]
/// with sockets, never a new kind.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, PartialOrd, Ord)]
pub enum NodeKind {
    /// The root: the venue floor plus the audience direction. Exactly one per
    /// venue, and the only node with no parent.
    Venue,
    /// A top-level frame in the venue.
    Layer,
    /// A transform that can hold children without a model of its own.
    Group,
    /// A deck or riser — a surface other things stand on.
    Stage,
    /// Truss segments carrying one `along(t)` over their total length.
    Run,
    /// A vertical run, height in 0.5 m steps.
    Tower,
    /// Anything else in the catalog.
    Piece,
    /// A light's placement. Its node and fixture row share an id.
    Fixture,
    /// `count` copies of `catalog_ref` spread over `span`. Its children are
    /// derived at solve time, not stored.
    Array,
}

impl NodeKind {
    pub const ALL: [NodeKind; 9] = [
        NodeKind::Venue,
        NodeKind::Layer,
        NodeKind::Group,
        NodeKind::Stage,
        NodeKind::Run,
        NodeKind::Tower,
        NodeKind::Piece,
        NodeKind::Fixture,
        NodeKind::Array,
    ];

    /// The wire name, shared with the database's `kind` column.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            NodeKind::Venue => "venue",
            NodeKind::Layer => "layer",
            NodeKind::Group => "group",
            NodeKind::Stage => "stage",
            NodeKind::Run => "run",
            NodeKind::Tower => "tower",
            NodeKind::Piece => "piece",
            NodeKind::Fixture => "fixture",
            NodeKind::Array => "array",
        }
    }

    #[must_use]
    pub fn from_name(name: &str) -> Option<NodeKind> {
        NodeKind::ALL.into_iter().find(|k| k.as_str() == name)
    }
}

/// The socket the resolver synthesizes on the root, standing for the venue
/// floor. The root has no catalog entry, so it has no authored sockets; this
/// one is the host every free placement on the floor mates with.
pub const FLOOR_SOCKET: &str = "floor";

/// The other socket the resolver synthesizes on the root: the **grid**, a
/// down-facing plane at the venue origin.
///
/// The placement vocabulary is `(u, v, yaw, trim)` on a surface,
/// and `trim` is "how high it flies" — but a plane facing *up* gives a flown
/// fixture an upward beam, because beam is the mount normal. A rig hung from a
/// grid is the case `trim` was written for, so the grid is a host in its own
/// right rather than a special case inside the floor. Everything else about it
/// is the floor: same origin, same `(u, v)`, same `trim`.
pub const RIG_SOCKET: &str = "rig";

/// The room's four walls, each facing in. `back` is upstage, `front` is
/// behind the house, `left` and `right` are stage left and stage right.
pub const WALL_SOCKETS: [&str; 4] = ["wall_back", "wall_front", "wall_left", "wall_right"];

/// The root's own parameters: how wide, deep and high the room is, in
/// metres. A venue with none of them is open floor with no walls.
pub const ROOM_PARAMS: [&str; 3] = ["width", "depth", "height"];

/// The root's parameter for how light its walls and ceiling are painted:
/// the share of light they send back. Read it through [`wall_shade`].
pub const WALL_SHADE_PARAM: &str = "shade";

/// A room's walls before anyone has chosen: matt dark grey, a hall's
/// painted walls.
pub const WALL_SHADE: f32 = 0.18;

/// The darkest and lightest a wall can be painted: black-box black to
/// white plaster. No paint sends back nothing, or everything.
pub const WALL_SHADES: std::ops::RangeInclusive<f32> = 0.02..=0.85;

/// The parameters held in radians in the graph and quoted in **degrees** at
/// every surface a person or an agent reads.
///
/// One list, named here because the graph owns the parameter vocabulary, so the
/// tree rendering and the Python facade's conversion cannot come to disagree
/// about which parameter is an angle. `yaw` is not in it: a turn about a joint
/// lives on the edge, not on the node.
pub const ANGLE_PARAMS: [&str; 2] = ["pan", "tilt"];

/// The parameters that say where on a host surface a socket-mounted node sits.
pub const SEAT_PARAMS: [&str; 3] = ["u", "v", "trim"];

/// A node's parameters, by key. The vocabulary is `u`, `v`, `trim` on a
/// placement; `span`, `angle`, `faces` on a generated piece; `count`, `span` on
/// an array.
///
/// Deliberately untyped: the database column is `(node_id, key, value)`, and a
/// struct-per-kind here would be a second declaration of the same list.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Params(BTreeMap<String, f64>);

impl Params {
    #[must_use]
    pub fn get(&self, key: &str, default: f64) -> f64 {
        self.0.get(key).copied().unwrap_or(default)
    }

    #[must_use]
    pub fn lookup(&self, key: &str) -> Option<f64> {
        self.0.get(key).copied()
    }

    /// Set one key. A non-finite value is dropped rather than stored: NaN in a
    /// transform poisons every descendant's pose, and there is no pose a caller
    /// could have meant by it.
    pub fn set(&mut self, key: impl Into<String>, value: f64) {
        if value.is_finite() {
            self.0.insert(key.into(), value);
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, f64)> {
        self.0.iter().map(|(k, v)| (k.as_str(), *v))
    }
}

impl FromIterator<(String, f64)> for Params {
    fn from_iter<T: IntoIterator<Item = (String, f64)>>(iter: T) -> Self {
        let mut params = Params::default();
        for (key, value) in iter {
            params.set(key, value);
        }
        params
    }
}

/// One row of `venue_nodes`.
#[derive(Clone, Debug)]
pub struct Node {
    /// Stable identity, and what an edge names.
    pub id: String,
    pub kind: NodeKind,
    /// What geometry this node has: a catalog piece id for structure, the
    /// fixture bundle path for a [`NodeKind::Fixture`]. `None` on the root.
    ///
    /// One meaning for every kind — *the thing that says what shape this is* —
    /// which is what lets a socket supply answer for a light without knowing
    /// the patch it came from. A fixture used to carry its own row id here,
    /// which the [`Self::id`] already is.
    pub catalog_ref: Option<String>,
    pub label: Option<String>,
    pub params: Params,
}

impl Node {
    /// What this node looks like. `None` for a light, for a node with no
    /// geometry, and for a ref that names nothing.
    #[must_use]
    pub fn asset(&self) -> Option<AssetRef> {
        AssetRef::of(self.kind, self.catalog_ref.as_deref())
    }

    #[must_use]
    pub fn piece(&self) -> Option<&'static Piece> {
        self.asset()?.piece()
    }

    /// The frame of this node's transform, and what its children hang from,
    /// when it is drawn at `world`. A light's is where its clamp holds it,
    /// before its rest aim turns the head. Anything else's is `world`.
    #[must_use]
    pub fn mount(&self, world: DMat4) -> DMat4 {
        mount_of(self.kind, &self.params, world)
    }

    /// Parameters the resolver and this node's geometry actually consume when
    /// it hangs by `edge`. `yaw` is the mate's turn and lives on the edge; a
    /// node placed by a transform has neither it nor a place on a surface.
    #[must_use]
    pub fn parameter_names(&self, edge: Option<&Edge>) -> Vec<&'static str> {
        // The room is not placed on anything: all it has is its size, its
        // paint and what its people are like.
        if self.kind == NodeKind::Venue {
            return ROOM_PARAMS
                .into_iter()
                .chain([
                    WALL_SHADE_PARAM,
                    crate::audience::PEOPLE_PARAM,
                    crate::audience::DRESS_PARAM,
                    crate::audience::PHONES_PARAM,
                ])
                .collect();
        }
        let mated = edge.is_some_and(|edge| edge.mate().is_some());
        let mut names = if mated {
            SEAT_PARAMS.to_vec()
        } else {
            Vec::new()
        };
        match self.kind {
            NodeKind::Fixture => names.extend(ANGLE_PARAMS),
            NodeKind::Array => names.extend(["count", "span"]),
            _ => {}
        }
        if let Some(Geometry::Procedural(family)) = self.piece().map(|piece| piece.geometry) {
            if !names.contains(&family.param()) {
                names.push(family.param());
            }
        }
        if matches!(self.asset(), Some(AssetRef::Audience)) {
            names.extend([
                crate::audience::DENSITY_PARAM,
                crate::audience::DRESS_PARAM,
                crate::audience::PHONES_PARAM,
            ]);
        }
        if mated {
            names.push("yaw");
        }
        names
    }
}

/// Where a node hangs — the placement columns of its `venue_nodes` row, kept
/// rather than discarded the moment the drag ends. Every node but the root has
/// exactly one.
///
/// As JSON it is the row's columns: `parent` with either `mySocket`,
/// `theirSocket` and `roll`, or `transform`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "EdgeColumns", into = "EdgeColumns")]
pub struct Edge {
    pub parent: String,
    pub attachment: Attachment,
    /// Position among this parent's children. Unordered nodes follow ordered ones.
    pub sibling_order: Option<u32>,
}

/// How a node is held to its parent. Either way it is one relation to the
/// parent's frame, so the node follows the parent and stores no world pose.
#[derive(Clone, Debug, PartialEq)]
pub enum Attachment {
    /// Bolted by a socket. Where on the host it sits is the node's `u`, `v`
    /// and `trim`.
    Socket(Mate),
    /// Held at exactly this transform from the parent, through no socket on
    /// either side: what an imported rig states, and how a piece with no
    /// sockets hangs. The node's `u`, `v` and `trim` mean nothing here.
    ///
    /// Any node can be the parent but an array. A light carries what hangs on
    /// it by its mount ([`Node::mount`]), so neither its rest aim nor its show
    /// moves it, unless it hangs from a part of the light.
    Free {
        at: LocalTransform,
        /// The geometry of the parent's GDTF that `at` is measured from, as an
        /// MVR's `ChildPosition` names it
        /// ([`crate::definition::Imported::geometry`]). Kept as written: what
        /// it names is found again at every solve.
        geometry: Option<String>,
    },
}

/// A socket joint: which of the parent's sockets, by which of the node's own.
#[derive(Clone, Debug, PartialEq)]
pub struct Mate {
    pub my_socket: String,
    pub their_socket: String,
    /// The mate's turn about the shared normal, radians. On a surface
    /// placement this is what the stage vocabulary calls **yaw**; the column is
    /// `roll` because a socket's freedom is a roll, and one number should not
    /// have two homes. Clamped by the host socket's [`RollFreedom`] at solve.
    pub roll: f64,
}

impl Edge {
    pub fn mated(
        parent: impl Into<String>,
        my_socket: impl Into<String>,
        their_socket: impl Into<String>,
        roll: f64,
    ) -> Self {
        Self {
            parent: parent.into(),
            sibling_order: None,
            attachment: Attachment::Socket(Mate {
                my_socket: my_socket.into(),
                their_socket: their_socket.into(),
                roll,
            }),
        }
    }

    pub fn free(parent: impl Into<String>, transform: LocalTransform) -> Self {
        Self {
            parent: parent.into(),
            sibling_order: None,
            attachment: Attachment::Free {
                at: transform,
                geometry: None,
            },
        }
    }

    /// The socket joint, or `None` for a node placed by a transform.
    #[must_use]
    pub fn mate(&self) -> Option<&Mate> {
        match &self.attachment {
            Attachment::Socket(mate) => Some(mate),
            Attachment::Free { .. } => None,
        }
    }

    pub fn mate_mut(&mut self) -> Option<&mut Mate> {
        match &mut self.attachment {
            Attachment::Socket(mate) => Some(mate),
            Attachment::Free { .. } => None,
        }
    }

    /// Whether the node is bolted to `socket` of `parent`.
    #[must_use]
    pub fn is_on(&self, parent: &str, socket: &str) -> bool {
        self.parent == parent && self.mate().is_some_and(|mate| mate.their_socket == socket)
    }
}

/// The placement as `venue_nodes` and JSON spell it: every column optional,
/// with [`Edge`] the only two ways of filling them in.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EdgeColumns {
    pub parent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sibling_order: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub my_socket: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub their_socket: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub roll: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transform: Option<LocalTransform>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_geometry: Option<String>,
}

/// The columns name no parent, or are not exactly one kind of attachment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MixedPlacement;

impl std::fmt::Display for MixedPlacement {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(
            "a placement is a parent with either a socket pair and a roll, \
             or a transform and perhaps a geometry of the parent",
        )
    }
}

impl std::error::Error for MixedPlacement {}

impl TryFrom<EdgeColumns> for Edge {
    type Error = MixedPlacement;

    fn try_from(columns: EdgeColumns) -> Result<Self, MixedPlacement> {
        let mut edge = match columns {
            EdgeColumns {
                parent: Some(parent),
                my_socket: Some(my_socket),
                their_socket: Some(their_socket),
                roll: Some(roll),
                transform: None,
                parent_geometry: None,
                ..
            } => Edge::mated(parent, my_socket, their_socket, roll),
            EdgeColumns {
                parent: Some(parent),
                my_socket: None,
                their_socket: None,
                roll: None,
                transform: Some(at),
                parent_geometry: geometry,
                sibling_order,
            } => Edge {
                parent,
                sibling_order,
                attachment: Attachment::Free { at, geometry },
            },
            _ => return Err(MixedPlacement),
        };
        edge.sibling_order = columns.sibling_order;
        Ok(edge)
    }
}

impl From<Edge> for EdgeColumns {
    fn from(edge: Edge) -> Self {
        let columns = EdgeColumns {
            parent: Some(edge.parent),
            sibling_order: edge.sibling_order,
            ..EdgeColumns::default()
        };
        match edge.attachment {
            Attachment::Socket(mate) => EdgeColumns {
                my_socket: Some(mate.my_socket),
                their_socket: Some(mate.their_socket),
                roll: Some(mate.roll),
                ..columns
            },
            Attachment::Free { at, geometry } => EdgeColumns {
                transform: Some(at),
                parent_geometry: geometry,
                ..columns
            },
        }
    }
}

/// A rigid transform in the parent's frame: metres and a unit quaternion, in
/// this layer's Y-up space. Always finite and never a scale or a mirror, so a
/// subtree under one is still made of rigid poses; how big a piece is belongs
/// to its geometry.
///
/// Stored and sent as `[x, y, z, qx, qy, qz, qw]`, one value: two devices
/// moving the same node end on one of the two places, never on one's position
/// with the other's turn.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "[f64; 7]", into = "[f64; 7]")]
pub struct LocalTransform {
    translation: DVec3,
    rotation: DQuat,
}

/// How far from its parent a node can be placed along one axis, in metres:
/// past this an `f64` pose no longer holds a micrometre.
pub const MAX_OFFSET_M: f64 = 1e6;

/// How far a quaternion's squared length or a basis may be off unit and still
/// be the rotation it was meant as: the digits a file format rounds away.
const RIGID_TOLERANCE: f64 = 1e-3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransformError {
    /// NaN, infinite, or more than [`MAX_OFFSET_M`] away.
    OutOfRange,
    /// Not a rotation: a quaternion of another length, or a matrix that
    /// scales, shears or mirrors.
    NotRigid,
}

impl std::fmt::Display for TransformError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TransformError::OutOfRange => write!(
                f,
                "a placement is finite and within {MAX_OFFSET_M} m of its parent"
            ),
            TransformError::NotRigid => {
                f.write_str("a placement turns and moves: it cannot scale, shear or mirror")
            }
        }
    }
}

impl std::error::Error for TransformError {}

impl LocalTransform {
    pub const IDENTITY: LocalTransform = LocalTransform {
        translation: DVec3::ZERO,
        rotation: DQuat::IDENTITY,
    };

    pub fn new(translation: DVec3, rotation: DQuat) -> Result<Self, TransformError> {
        let length = rotation.length_squared();
        if !translation.is_finite()
            || translation.abs().max_element() > MAX_OFFSET_M
            || !length.is_finite()
        {
            return Err(TransformError::OutOfRange);
        }
        let off = (length - 1.0).abs();
        if off > RIGID_TOLERANCE {
            return Err(TransformError::NotRigid);
        }
        Ok(Self {
            translation,
            // One that is already unit is left alone, so reading and writing
            // a stored transform does not walk it away from itself.
            rotation: if off > 1e-12 {
                rotation.normalize()
            } else {
                rotation
            },
        })
    }

    pub fn from_matrix(matrix: DMat4) -> Result<Self, TransformError> {
        if !matrix.is_finite() {
            return Err(TransformError::OutOfRange);
        }
        let basis = DMat3::from_mat4(matrix);
        if !(basis.transpose() * basis).abs_diff_eq(DMat3::IDENTITY, RIGID_TOLERANCE)
            || basis.determinant() < 0.0
            || !matrix.row(3).abs_diff_eq(glam::DVec4::W, RIGID_TOLERANCE)
        {
            return Err(TransformError::NotRigid);
        }
        Self::new(
            matrix.w_axis.truncate(),
            DQuat::from_mat3(&basis).normalize(),
        )
    }

    /// Where `world` is from `parent`: the transform that keeps a node where
    /// it stands when it is attached to another parent. Either one's frame is
    /// its [`NodePose::mount`].
    pub fn between(parent: DMat4, world: DMat4) -> Result<Self, TransformError> {
        Self::from_matrix(parent.inverse() * world)
    }

    #[must_use]
    pub fn translation(&self) -> DVec3 {
        self.translation
    }

    #[must_use]
    pub fn rotation(&self) -> DQuat {
        self.rotation
    }

    #[must_use]
    pub fn matrix(&self) -> DMat4 {
        DMat4::from_rotation_translation(self.rotation, self.translation)
    }
}

impl TryFrom<[f64; 7]> for LocalTransform {
    type Error = TransformError;

    fn try_from([x, y, z, qx, qy, qz, qw]: [f64; 7]) -> Result<Self, TransformError> {
        Self::new(DVec3::new(x, y, z), DQuat::from_xyzw(qx, qy, qz, qw))
    }
}

impl From<LocalTransform> for [f64; 7] {
    fn from(transform: LocalTransform) -> Self {
        let [x, y, z] = transform.translation.to_array();
        let [qx, qy, qz, qw] = transform.rotation.to_array();
        [x, y, z, qx, qy, qz, qw]
    }
}

/// One row of `venue_constraints` — a far end. A **check**, never an edge: it
/// is evaluated after the solve and never participates in it.
#[derive(Clone, Debug, PartialEq)]
pub struct Constraint {
    pub node: String,
    pub my_socket: String,
    pub target_node: String,
    pub target_socket: String,
}

/// Not [`crate::snap::SocketLookup`], which keys on a catalog id alone: a
/// generated piece's sockets are a function of its **parameters** (a 3 m truss
/// and a 6 m truss have different end frames), so the node is the key. The
/// implementation lives in `crate::catalog`, which is the only module
/// that knows both the catalog and the geometry.
pub trait NodeSockets {
    /// `node`'s sockets in its own local (Y-up) frame.
    fn sockets(&self, node: &Node) -> Vec<ResolvedSocket>;

    /// A venue outlives a catalog: a row naming a piece that has since been
    /// dropped still has a pose, and [`Self::sockets`] is expected to give it
    /// something to hang by rather than nothing. Saying so is a *separate*
    /// question from placing it, and it is the supply's to answer — the
    /// resolver has no catalog of its own and must not grow one.
    ///
    /// Defaults to "yes", so a test table or a fixture supply does not have to
    /// have an opinion.
    fn is_known(&self, node: &Node) -> bool {
        let _ = node;
        true
    }

    /// The part of `node` that goes by `link`, from its pose.
    fn geometry(&self, node: &Node, link: &str) -> Hold {
        let _ = (node, link);
        Hold::UNREAD
    }

    /// `node`'s box in its own local frame, or `None` where the supply cannot
    /// measure one.
    ///
    /// The second thing a piece has besides sockets, and the reason `collisions`
    /// and `span_exceeds` were absent from [`Placement`]: a mate point says
    /// where a piece is bolted, and only a box says what it fills. Optional
    /// rather than required because a fixture is drawn from the patch and a
    /// dropped catalog entry has nothing left to measure — "unknown" is an
    /// answer the authoring layer can act on, where a guessed box is not.
    fn bounds(&self, node: &Node) -> Option<crate::aabb::DAabb> {
        let _ = node;
        None
    }
}

/// What a child of `parent` held by `attachment` is measured from, in the
/// room, where `mount` is the parent's [`Node::mount`]. A geometry that moves
/// is where the motors' home has it.
pub fn hold<S: NodeSockets + ?Sized>(
    sockets: &S,
    parent: &Node,
    mount: DMat4,
    attachment: &Attachment,
) -> Hold {
    let Attachment::Free {
        geometry: Some(link),
        ..
    } = attachment
    else {
        return Hold {
            frame: mount,
            moves: false,
            missing: None,
        };
    };
    let held = sockets.geometry(parent, link);
    Hold {
        frame: mount * head_turn(parent.kind, &parent.params) * held.frame,
        ..held
    }
}

/// These invariants are enforced where they live: at edge insert, not at
/// solve. The solve has no failure mode left.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EdgeError {
    /// No node with this id.
    UnknownNode(String),
    /// The parent named by the edge is not in the graph.
    UnknownParent(String),
    /// The root is the venue frame and has no parent.
    RootHasNoParent,
    LayerOutsideVenue,
    /// The edge names a geometry that is not one part of the parent.
    Geometry {
        link: String,
        why: LinkError,
    },
    /// The parent is the child, or one of its descendants.
    Cycle {
        child: String,
        parent: String,
    },
    /// The parent is an array. Its members are derived at solve time and have
    /// no rows, so there is no copy an edge could name.
    ParentIsArray(String),
    /// The child's catalog entry has no socket by that name.
    MissingSocket {
        node: String,
        socket: String,
    },
    /// The parent's catalog entry has no socket by that name.
    MissingHostSocket {
        node: String,
        socket: String,
    },
    /// The pair exists but cannot mate: different joint kinds, or the wrong
    /// halves (see [`crate::sockets::Polarity`]).
    Polarity {
        held: SocketType,
        host: SocketType,
    },
}

impl std::fmt::Display for EdgeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EdgeError::UnknownNode(id) => write!(f, "no node `{id}` in this venue"),
            EdgeError::UnknownParent(id) => write!(f, "no parent `{id}` in this venue"),
            EdgeError::LayerOutsideVenue => {
                f.write_str("a layer must hang directly from the venue")
            }
            EdgeError::Geometry { link, why } => {
                write!(f, "it cannot hang from `{link}`: {why}")
            }
            EdgeError::RootHasNoParent => f.write_str("the venue root cannot be attached"),
            EdgeError::ParentIsArray(id) => write!(
                f,
                "`{id}` is an array: its members are derived, so nothing can be bolted to it"
            ),
            EdgeError::Cycle { child, parent } => {
                write!(f, "`{parent}` is inside `{child}`, so attaching would loop")
            }
            EdgeError::MissingSocket { node, socket } => {
                write!(f, "`{node}` has no socket `{socket}`")
            }
            EdgeError::MissingHostSocket { node, socket } => {
                write!(f, "`{node}` has no socket `{socket}` to attach to")
            }
            EdgeError::Polarity { held, host } => write!(
                f,
                "a `{}` socket does not mate a `{}` socket",
                held.as_str(),
                host.as_str()
            ),
        }
    }
}

impl std::error::Error for EdgeError {}

/// A constraint is what the builder writes down *instead of* a second parent,
/// so it is admitted on the same terms as an edge: both ends name a row, both
/// rows have the socket, and the pair could mate. The one invariant an edge
/// has and a constraint does not is acyclicity — a check never participates in
/// the solve, so it cannot loop.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConstraintError {
    /// No node with this id holds the constrained end.
    UnknownNode(String),
    /// No node with this id holds the far end.
    UnknownTarget(String),
    /// The constrained end is an array. Its ends belong to derived members,
    /// which hold no rows, so the anchor's socket is not one end but `count`.
    NodeIsArray(String),
    /// The far end is an array, for the same reason.
    TargetIsArray(String),
    /// The constrained node's geometry has no socket by that name.
    MissingSocket { node: String, socket: String },
    /// The target node's geometry has no socket by that name.
    MissingTargetSocket { node: String, socket: String },
    /// The pair exists but cannot mate, so no placement could ever satisfy it.
    Polarity { held: SocketType, host: SocketType },
}

impl std::fmt::Display for ConstraintError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConstraintError::UnknownNode(id) => write!(f, "no node `{id}` in this venue"),
            ConstraintError::UnknownTarget(id) => {
                write!(f, "no target node `{id}` in this venue")
            }
            ConstraintError::NodeIsArray(id) | ConstraintError::TargetIsArray(id) => write!(
                f,
                "`{id}` is an array: its ends belong to its members, so one check cannot name them"
            ),
            ConstraintError::MissingSocket { node, socket }
            | ConstraintError::MissingTargetSocket { node, socket } => {
                write!(f, "`{node}` has no socket `{socket}`")
            }
            ConstraintError::Polarity { held, host } => write!(
                f,
                "a `{}` socket does not mate a `{}` socket",
                held.as_str(),
                host.as_str()
            ),
        }
    }
}

impl std::error::Error for ConstraintError {}

/// Built from the four tables and handed to [`resolve`]. Nodes are keyed by id
/// and edges by child id, so "exactly one parent" is a map key here just as it
/// is a primary key in the schema.
#[derive(Clone, Debug)]
pub struct VenueGraph {
    root: String,
    nodes: BTreeMap<String, Node>,
    edges: BTreeMap<String, Edge>,
    constraints: Vec<Constraint>,
    warnings: Vec<NodeWarning>,
}

/// How far apart across a face two fixtures may sit and still be one row, in
/// metres: a row is one line, and a floor holds many.
pub const ROW_LINE_M: f64 = 1e-3;

impl VenueGraph {
    #[must_use]
    pub fn new(root: Node) -> Self {
        let mut nodes = BTreeMap::new();
        let root_id = root.id.clone();
        nodes.insert(root_id.clone(), root);
        Self {
            root: root_id,
            nodes,
            edges: BTreeMap::new(),
            constraints: Vec::new(),
            warnings: Vec::new(),
        }
    }

    #[must_use]
    pub fn root(&self) -> &str {
        &self.root
    }

    /// Add a node before its edge, so [`Self::attach`] can check the joint
    /// against the node's own sockets. A writer attaches it straight after; a
    /// node with no edge is not something a venue stores.
    pub fn insert(&mut self, node: Node) {
        self.nodes.insert(node.id.clone(), node);
    }

    #[must_use]
    pub fn node(&self, id: &str) -> Option<&Node> {
        self.nodes.get(id)
    }

    pub fn nodes(&self) -> impl Iterator<Item = &Node> {
        self.nodes.values()
    }

    #[must_use]
    pub fn edge(&self, id: &str) -> Option<&Edge> {
        self.edges.get(id)
    }

    /// The row `member` is in: the fixtures `same_model` accepts that hang on
    /// the same host face along the same line, ordered along it.
    ///
    /// Derived, never stored: the graph keeps where each light sits, and "the
    /// row" is a reading of that, so there is no row id to go stale when a
    /// light is deleted by hand. Lights at another depth of a floor are beside
    /// the row, not in it.
    pub fn row_of(&self, member: &str, same_model: impl Fn(&Node) -> bool) -> Vec<&Node> {
        let (Some(node), Some(edge)) = (self.node(member), self.edge(member)) else {
            return Vec::new();
        };
        let Some(mate) = edge.mate() else {
            return Vec::new();
        };
        let across = node.params.get("v", 0.0);
        let mut row: Vec<&Node> = self
            .nodes()
            .filter(|sibling| sibling.kind == NodeKind::Fixture)
            .filter(|sibling| {
                self.edge(&sibling.id)
                    .is_some_and(|joint| joint.is_on(&edge.parent, &mate.their_socket))
            })
            .filter(|sibling| (sibling.params.get("v", 0.0) - across).abs() < ROW_LINE_M)
            .filter(|sibling| same_model(sibling))
            .collect();
        row.sort_by(|a, b| a.params.get("u", 0.0).total_cmp(&b.params.get("u", 0.0)));
        row
    }

    #[must_use]
    pub fn constraints(&self) -> &[Constraint] {
        &self.constraints
    }

    /// The **only** checked writer of a constraint, as [`Self::attach`] is of
    /// an edge, and admitted on the same terms — see [`ConstraintError`]. A
    /// check that could not be met by any placement is a typo, and reporting
    /// it every solve as `Dangling` would say the rig is wrong where the
    /// paperwork is.
    pub fn constrain<S: NodeSockets + ?Sized>(
        &mut self,
        constraint: Constraint,
        sockets: &S,
    ) -> Result<(), ConstraintError> {
        self.check_constraint(&constraint, sockets)?;
        self.constraints.push(constraint);
        Ok(())
    }

    /// The loader's entry point, and [`Self::insert_placed`]'s reason: rows
    /// outlive catalogs, and re-checking a stored check on read would mean a
    /// venue whose catalog entry has since been dropped loses the rest of its
    /// paperwork too. A check whose ends no longer resolve reports
    /// [`ConstraintStatus::Dangling`] and claims nothing, which is the whole
    /// of what the solve has to do about it.
    pub fn load_constraint(&mut self, constraint: Constraint) {
        self.constraints.push(constraint);
    }

    pub fn check_constraint<S: NodeSockets + ?Sized>(
        &self,
        constraint: &Constraint,
        sockets: &S,
    ) -> Result<(), ConstraintError> {
        let node = self
            .nodes
            .get(&constraint.node)
            .ok_or_else(|| ConstraintError::UnknownNode(constraint.node.clone()))?;
        let target = self
            .nodes
            .get(&constraint.target_node)
            .ok_or_else(|| ConstraintError::UnknownTarget(constraint.target_node.clone()))?;
        if node.kind == NodeKind::Array {
            return Err(ConstraintError::NodeIsArray(constraint.node.clone()));
        }
        if target.kind == NodeKind::Array {
            return Err(ConstraintError::TargetIsArray(
                constraint.target_node.clone(),
            ));
        }
        let held = self
            .socket_on(node, &constraint.my_socket, sockets)
            .ok_or_else(|| ConstraintError::MissingSocket {
                node: constraint.node.clone(),
                socket: constraint.my_socket.clone(),
            })?;
        let host = self
            .socket_on(target, &constraint.target_socket, sockets)
            .ok_or_else(|| ConstraintError::MissingTargetSocket {
                node: constraint.target_node.clone(),
                socket: constraint.target_socket.clone(),
            })?;
        if !held.socket_type.mates(host.socket_type) {
            return Err(ConstraintError::Polarity {
                held: held.socket_type,
                host: host.socket_type,
            });
        }
        Ok(())
    }

    /// This is the **only** writer of an edge, which is what makes the acyclic
    /// invariant an insertion-order property rather than a check the solver has
    /// to repeat.
    pub fn attach<S: NodeSockets + ?Sized>(
        &mut self,
        child: &str,
        edge: Edge,
        sockets: &S,
    ) -> Result<(), EdgeError> {
        self.check_edge(child, &edge, sockets)?;
        self.edges.insert(child.to_string(), edge);
        Ok(())
    }

    /// The loader's entry point. [`Self::attach`] is the writer and enforces
    /// the invariants there; re-enforcing them on read would mean a venue whose
    /// catalog entry has since been dropped fails to load at all, instead of
    /// reporting one node as [`Warning::UnknownCatalogRef`] and drawing the
    /// rest. Rows outlive catalogs.
    ///
    /// The node and its edge arrive together because an edge naming a row this
    /// graph does not hold is a relation to nothing: it would place nothing and
    /// leave the walk re-checking at every step what the graph can simply not
    /// contain. Two tables, one call — the join is the loader's, and every id
    /// an edge names is a node's.
    ///
    /// The solve is still total: a cycle among loaded rows cannot be reached
    /// from the root, so its members simply get no pose.
    pub fn insert_placed(&mut self, node: Node, edge: Edge) {
        let id = node.id.clone();
        self.insert(node);
        self.edges.insert(id, edge);
    }

    /// The child is a node by construction: [`Self::attach`] takes one that is
    /// already here and [`Self::insert_placed`] brings its own.
    pub fn relations(&self) -> impl Iterator<Item = (&Node, &Edge)> {
        self.edges
            .iter()
            .filter_map(|(child, edge)| Some((self.nodes.get(child)?, edge)))
    }

    /// Shared by the solver and Stage tree. Stable sort retains node id order
    /// for equal positions (including concurrent edits) and old venues.
    pub fn children(&self) -> BTreeMap<&str, Vec<(&Node, &Edge)>> {
        let mut children: BTreeMap<&str, Vec<(&Node, &Edge)>> = BTreeMap::new();
        for (child, edge) in self.relations() {
            children
                .entry(&edge.parent)
                .or_default()
                .push((child, edge));
        }
        for siblings in children.values_mut() {
            siblings.sort_by_key(|(_, edge)| (edge.sibling_order.is_none(), edge.sibling_order));
        }
        children
    }

    /// A row can be dropped before the graph exists — a `kind` outside the
    /// alphabet has no variant to become — and the caller reads one channel for
    /// "what did this venue have to decide for me", not two.
    pub fn warn(&mut self, node: impl Into<String>, warning: Warning) {
        self.warnings.push(NodeWarning {
            node: node.into(),
            warning,
        });
    }

    pub fn check_edge<S: NodeSockets + ?Sized>(
        &self,
        child: &str,
        edge: &Edge,
        sockets: &S,
    ) -> Result<(), EdgeError> {
        let child_node = self
            .nodes
            .get(child)
            .ok_or_else(|| EdgeError::UnknownNode(child.to_string()))?;
        if child == self.root {
            return Err(EdgeError::RootHasNoParent);
        }
        let parent_node = self
            .nodes
            .get(&edge.parent)
            .ok_or_else(|| EdgeError::UnknownParent(edge.parent.clone()))?;

        if child_node.kind == NodeKind::Layer && edge.parent != self.root {
            return Err(EdgeError::LayerOutsideVenue);
        }

        // Invariant 5: an array is not a host. Its members are derived at
        // solve time and hold no rows, so an edge naming the anchor would seat
        // one child through the same socket on all of them, place it at the
        // anchor — a seat with no geometry — and close that socket on every
        // copy. What the builder means is an edge per member, and members are
        // exactly what the array says it does not have.
        if parent_node.kind == NodeKind::Array {
            return Err(EdgeError::ParentIsArray(edge.parent.clone()));
        }

        // Invariant 1: acyclic. The parent must not be the child or inside it.
        // Walking *up* from the parent is the cheap direction: the chain is
        // bounded by the node count, and a graph that already satisfies the
        // invariant has no loop to fall into.
        let mut cursor = Some(edge.parent.as_str());
        let mut budget = self.nodes.len();
        while let Some(id) = cursor {
            if id == child {
                return Err(EdgeError::Cycle {
                    child: child.to_string(),
                    parent: edge.parent.clone(),
                });
            }
            let Some(next) = budget.checked_sub(1) else {
                break;
            };
            budget = next;
            cursor = self.edges.get(id).map(|e| e.parent.as_str());
        }

        let mate = match &edge.attachment {
            Attachment::Socket(mate) => mate,
            // A transform is from the parent's own frame, which every node has
            // whatever its geometry: nothing more to ask of either end.
            Attachment::Free { geometry: None, .. } => return Ok(()),
            Attachment::Free {
                geometry: Some(link),
                ..
            } => {
                return match sockets.geometry(parent_node, link).missing {
                    Some(why) => Err(EdgeError::Geometry {
                        link: link.clone(),
                        why,
                    }),
                    None => Ok(()),
                };
            }
        };

        // Invariant 3: a resolvable, polarity-compatible socket pair.
        let held = find_socket(&sockets.sockets(child_node), &mate.my_socket).ok_or_else(|| {
            EdgeError::MissingSocket {
                node: child.to_string(),
                socket: mate.my_socket.clone(),
            }
        })?;
        let host = self
            .socket_on(parent_node, &mate.their_socket, sockets)
            .ok_or_else(|| EdgeError::MissingHostSocket {
                node: edge.parent.clone(),
                socket: mate.their_socket.clone(),
            })?;
        if !held.socket_type.mates(host.socket_type) {
            return Err(EdgeError::Polarity {
                held: held.socket_type,
                host: host.socket_type,
            });
        }
        Ok(())
    }

    /// Drop a node, everything hanging off it, and every check either end of it
    /// held. The root is the room itself and is never removed.
    pub fn remove(&mut self, id: &str) {
        if id == self.root {
            return;
        }
        for gone in self.subtree(id) {
            self.nodes.remove(&gone);
            self.edges.remove(&gone);
            self.constraints
                .retain(|check| check.node != gone && check.target_node != gone);
            self.warnings.retain(|warning| warning.node != gone);
        }
    }

    /// Every id is a node's: the walk follows edges, and an edge names a node
    /// ([`Self::insert_placed`]).
    #[must_use]
    /// Every parent precedes its children — a contract, not an accident:
    /// `duplicate` replays this list as one `attach` per node and each step
    /// names its parent's *copy*, so a child arriving before its parent would
    /// be silently skipped. (It was: the first version returned ids in sort
    /// order, and a chain whose minted ids happened to sort against the tree
    /// copied only its alphabetical prefix.)
    pub fn subtree(&self, id: &str) -> Vec<String> {
        self.walk_from([id])
            .into_iter()
            .map(str::to_owned)
            .collect()
    }

    /// Visit the starting nodes, then everything they carry, once each.
    /// Starting with both a child and a parent keeps the given order. Use
    /// [`Self::subtree`] from the room root for parent-first ordering.
    #[must_use]
    pub fn walk_from<'a>(&'a self, ids: impl IntoIterator<Item = &'a str>) -> Vec<&'a str> {
        // In id order, as `edges` is, so the walk is deterministic.
        let mut children: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for (child, edge) in &self.edges {
            children.entry(&edge.parent).or_default().push(child);
        }
        let mut seen = BTreeSet::new();
        let mut out: Vec<_> = ids.into_iter().filter(|id| seen.insert(*id)).collect();
        let mut cursor = 0;
        while let Some(parent) = out.get(cursor) {
            let grown = children.remove(parent).unwrap_or_default();
            out.extend(grown.into_iter().filter(|child| seen.insert(child)));
            cursor += 1;
        }
        out
    }

    fn socket_on<S: NodeSockets + ?Sized>(
        &self,
        node: &Node,
        name: &str,
        sockets: &S,
    ) -> Option<ResolvedSocket> {
        find_socket(&sockets_of(sockets, node), name)
    }
}

/// Synthesized rather than authored because the root has no catalog entry, and
/// because a free placement wants exactly one host on the floor rather than one
/// per deck the room happens to contain.
///
/// Its frame fixes what `(u, v)` mean on the floor: `+Z` is up, `+X` (the
/// tangent) is **stage right**, and the bitangent `Z x X` is therefore
/// **toward the house** — three space `-Z`, which is data space `-Y`
/// (`fixture_kinematics::StageDirection::House`). So `+v` runs out over the
/// crowd and upstage is at `-v`.
///
/// Worth naming in both spaces because the data-to-three swap is a *mirror*
/// (see [`crate::coords`]), so a sign read in one space and checked in the
/// other comes out back to front. That mirror is also why a stored pose comes
/// back through [`invert_placement`] rather than through a sign convention
/// anyone has to remember.
#[cfg(test)]
fn floor_socket() -> ResolvedSocket {
    find_socket(&root_sockets(&Params::default()), FLOOR_SOCKET).expect("a room has a floor")
}

/// A room's size, when it has one: `[width, depth, height]` in metres, off
/// the root's [`ROOM_PARAMS`]. All three, each more than nothing, or the
/// room is open floor.
#[must_use]
pub fn room_size(params: &Params) -> Option<[f64; 3]> {
    let size = ROOM_PARAMS.map(|key| params.lookup(key).filter(|metres| *metres > 0.0));
    Some([size[0]?, size[1]?, size[2]?])
}

/// How light the room's walls and ceiling are painted, always within
/// [`WALL_SHADES`]: a venue that never chose has [`WALL_SHADE`].
#[must_use]
pub fn wall_shade(params: &Params) -> f32 {
    params
        .lookup(WALL_SHADE_PARAM)
        .filter(|shade| shade.is_finite())
        .map_or(WALL_SHADE, |shade| {
            (shade as f32).clamp(*WALL_SHADES.start(), *WALL_SHADES.end())
        })
}

fn room_face(name: &str, position: DVec3, normal: DVec3, tangent: DVec3) -> ResolvedSocket {
    ResolvedSocket {
        name: name.to_string(),
        socket_type: SocketType::Ground,
        position,
        normal,
        tangent,
        mode: SocketMode::Face,
        outward: normal,
        roll: SocketType::Ground.roll(),
    }
}

/// The floor and the grid are always there, at the origin. A room with a
/// size ([`room_size`]) also has four walls around a floor centred on the
/// origin, each facing in. A wall's `u` runs level along it and its `v` runs
/// up it, from the wall's middle.
///
/// The ceiling is not a face of its own: it is the grid at the room's
/// height, so a thing hung from the ceiling is a thing on the grid with
/// that `trim`, and there is one way to hang from above.
///
/// The root has no catalog entry, so this is the only place these exist.
/// Read a node's sockets through [`sockets_of`], which answers for the root
/// here and for every other node from the supply.
#[must_use]
pub fn root_sockets(params: &Params) -> Vec<ResolvedSocket> {
    let up = crate::snap::WORLD_UP;
    let mut out = vec![
        room_face(FLOOR_SOCKET, DVec3::ZERO, up, DVec3::X),
        room_face(RIG_SOCKET, DVec3::ZERO, -up, DVec3::X),
    ];
    if let Some([width, depth, height]) = room_size(params) {
        // Upstage is three-space `+Z`; see the floor's frame above.
        let inward = [-DVec3::Z, DVec3::Z, DVec3::X, -DVec3::X];
        let reach = [depth, depth, width, width];
        for ((name, normal), reach) in WALL_SOCKETS.into_iter().zip(inward).zip(reach) {
            let middle = up * (height / 2.0) - normal * (reach / 2.0);
            out.push(room_face(name, middle, normal, up.cross(normal)));
        }
    }
    out
}

/// How far one of the room's faces runs along its `u` and across it, in
/// metres, or `None` for a face nothing can overrun: the floor and the grid
/// of a room with no size.
#[must_use]
pub fn root_face_size(params: &Params, name: &str) -> Option<(f64, f64)> {
    let [width, depth, height] = room_size(params)?;
    match name {
        FLOOR_SOCKET | RIG_SOCKET => Some((width, depth)),
        "wall_back" | "wall_front" => Some((width, height)),
        "wall_left" | "wall_right" => Some((depth, height)),
        _ => None,
    }
}

#[must_use]
pub fn sockets_of<S: NodeSockets + ?Sized>(sockets: &S, node: &Node) -> Vec<ResolvedSocket> {
    if node.kind == NodeKind::Venue {
        root_sockets(&node.params)
    } else {
        sockets.sockets(node)
    }
}

fn find_socket(sockets: &[ResolvedSocket], name: &str) -> Option<ResolvedSocket> {
    sockets.iter().find(|s| s.name == name).cloned()
}

/// How close a far end has to come before it counts as met, in metres. A
/// truss bolt hole is millimetres; anything looser is a gap someone can see.
pub const CONSTRAINT_TOLERANCE_M: f64 = 1e-3;

#[derive(Clone, Debug)]
pub struct NodePose {
    /// The node's id, or `"<array id>#<index>"` for a derived array member.
    pub node: String,
    pub kind: NodeKind,
    pub catalog_ref: Option<String>,
    pub label: Option<String>,
    pub parent: Option<String>,
    /// World transform in the socket layer's frame (Y-up, `f64`). A piece's
    /// mesh transform; a fixture's mount frame — see the module docs.
    pub world: DMat4,
    /// Which member of an array this is, for a derived node.
    pub array_index: Option<u32>,
    /// Whether it hangs, itself or through what it hangs on, from a part that
    /// the parent's motors carry, or from one that cannot be found. `world` is
    /// then only where it rests: nothing here follows the show.
    pub rides: bool,
    /// The parameters the pose was built from, so a caller that needs the
    /// generator's span or a placement's trim does not go back to the graph.
    pub params: Params,
}

impl NodePose {
    /// [`Node::asset`] of the node this pose is of.
    #[must_use]
    pub fn asset(&self) -> Option<AssetRef> {
        AssetRef::of(self.kind, self.catalog_ref.as_deref())
    }

    /// [`Node::mount`] of the node posed here.
    #[must_use]
    pub fn mount(&self) -> DMat4 {
        mount_of(self.kind, &self.params, self.world)
    }

    /// The stored convention: position in metres and the Euler triple, both in
    /// data space (Z-up) — what `scene_desc` carries, what `Mount::from_stored`
    /// reads, and what the pose columns this graph replaced held.
    #[must_use]
    pub fn data_pose(&self) -> ([f64; 3], [f64; 3]) {
        coords::data_pose_of_d(self.world)
    }

    /// The same pose as a data-space basis, with no trip through Euler angles —
    /// what `fixture_kinematics::Mount::from_frame` takes.
    #[must_use]
    pub fn data_basis(&self) -> (DVec3, glam::DMat3) {
        coords::data_basis_from_three(self.world)
    }

    /// Whether this pose stands for one physical object the set-piece layer
    /// draws — structure and props, one entry per thing in the room.
    ///
    /// False for the four poses that are frames rather than objects:
    /// - the **root**, which is the venue frame and has no geometry;
    /// - an **array anchor** (`array_index == None` on a [`NodeKind::Array`]),
    ///   which is the seat its members are spread over — it carries their
    ///   `catalog_ref`, so a consumer that does not skip it draws N+1 copies
    ///   with a second one on top of the middle member;
    /// - a node whose `catalog_ref` is absent, which has no geometry to stand
    ///   for;
    /// - an **audience area**, which is a place and not a thing.
    ///
    /// A [`NodeKind::Fixture`] is excluded too: it is a light, drawn from the
    /// patch with its own definition, not from the set-piece list.
    ///
    /// The predicate lives here because every consumer needs the same answer —
    /// the renderer's piece list and the agent binding's `venue.pieces` — and
    /// two copies of it are two chances to draw a different room.
    #[must_use]
    pub fn is_set_piece(&self) -> bool {
        self.catalog_ref.is_some()
            && !matches!(self.kind, NodeKind::Venue | NodeKind::Fixture)
            && !matches!(self.asset(), Some(AssetRef::Audience))
            && !(self.kind == NodeKind::Array && self.array_index.is_none())
    }

    /// Whether the set-piece layer draws this pose: every set piece, and a
    /// light with no definition to draw it from. That one's `catalog_ref` is a
    /// model instead of a definition, or is absent. It is still a light, so it
    /// is no set piece.
    #[must_use]
    pub fn is_drawn_as_piece(&self) -> bool {
        self.is_set_piece()
            || (self.kind == NodeKind::Fixture
                && (self.catalog_ref.is_none() || self.asset().is_some()))
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ConstraintStatus {
    /// The two sockets meet, within [`CONSTRAINT_TOLERANCE_M`].
    Satisfied,
    /// Both ends resolved and they do not meet, by this many metres.
    Violated { gap_m: f64 },
    /// One end does not resolve: the node is gone, unreachable, or has no
    /// such socket. The check claims nothing — both its sockets stay in
    /// [`ResolvedVenue::dangling`], because a relation to a node that is not
    /// in the room accounts for no end that is.
    Dangling,
}

#[derive(Clone, Debug)]
pub struct ConstraintReport {
    pub node: String,
    pub my_socket: String,
    pub target_node: String,
    pub target_socket: String,
    pub status: ConstraintStatus,
}

/// Only self-mating joints ([`crate::sockets::Polarity::Neutral`]) count: a
/// deck's four corners are not "dangling" for having nothing standing on them,
/// but the open end of a run is what a builder needs told about.
///
/// "Open" means no relation *accounts* for it: neither half of a joint is
/// dangling, and neither is an end a resolved [`Constraint`] checks — a far
/// end is exactly the case where the builder has already said what the socket
/// is for. A check whose target does not resolve
/// ([`ConstraintStatus::Dangling`]) says nothing about the room, so both its
/// ends stay open.
#[derive(Clone, Debug)]
pub struct DanglingSocket {
    pub node: String,
    pub socket: String,
    pub socket_type: SocketType,
}

/// Something resolving the venue had to decide for the caller — at load, or in
/// the solve.
#[derive(Clone, Debug, PartialEq)]
pub enum Warning {
    /// The row's `kind` is outside the alphabet, so it became no node at all
    /// and nothing it was carrying is placed. Held rather than fatal: one
    /// unreadable row is not a reason to lose the rig around it.
    UnknownKind(String),
    /// The node's `catalog_ref` names nothing, as [`AssetRef::parse`] reads it,
    /// so it has no geometry and no sockets. Left at its parent's mate point
    /// rather than dropped: a piece in the wrong place is debuggable, a piece
    /// that vanished is not.
    UnknownCatalogRef(String),
    /// The edge names a socket the geometry does not have. Same treatment.
    MissingSocket(String),
    /// The edge names a geometry its parent does not have: it is held to the
    /// parent itself.
    MissingGeometry { link: String, why: LinkError },
    /// It hangs from a geometry its parent's motors turn, and is only held
    /// where that rests ([`NodePose::rides`]).
    MovingGeometry(String),
    /// The requested roll is not a freedom this joint has, so it was quantized.
    RollClamped { requested: f64, applied: f64 },
    /// An array with a `count` outside `1..=`[`MAX_ARRAY_COUNT`].
    ArrayCountClamped { requested: f64, applied: u32 },
    /// The node's chain of parents never reaches the root, so it has no pose:
    /// an ancestor became no node ([`Self::UnknownKind`]), or two devices
    /// reparented into a loop. Writers never make this; it is reported so a
    /// damaged venue is not silently missing a branch.
    Unreachable,
}

/// Ceiling on a single array's expansion. ~500 nodes is the working bound for
/// a whole venue, so one array asking for more than
/// this is a typo, not a rig.
pub const MAX_ARRAY_COUNT: u32 = 512;

#[derive(Clone, Debug)]
pub struct NodeWarning {
    pub node: String,
    pub warning: Warning,
}

#[derive(Clone, Debug, Default)]
pub struct ResolvedVenue {
    poses: Vec<NodePose>,
    index: BTreeMap<String, usize>,
    constraints: Vec<ConstraintReport>,
    dangling: Vec<DanglingSocket>,
    warnings: Vec<NodeWarning>,
}

impl ResolvedVenue {
    /// Every placed node, depth-first with children in sibling order. An array
    /// node is followed by its derived members, which name it as their parent.
    pub fn poses(&self) -> impl Iterator<Item = &NodePose> {
        self.poses.iter()
    }

    #[must_use]
    pub fn pose(&self, node: &str) -> Option<&NodePose> {
        self.index.get(node).map(|i| &self.poses[*i])
    }

    #[must_use]
    pub fn constraints(&self) -> &[ConstraintReport] {
        &self.constraints
    }

    /// Every open structural socket, in solve order.
    #[must_use]
    pub fn dangling(&self) -> &[DanglingSocket] {
        &self.dangling
    }

    #[must_use]
    pub fn warnings(&self) -> &[NodeWarning] {
        &self.warnings
    }

    /// Reports **suggest fixes, they do not refuse** — the two hard errors are
    /// [`EdgeError`]s, raised before a write ever happens.
    #[must_use]
    pub fn placement(&self, node: &str) -> Placement {
        Placement {
            node: node.to_string(),
            parent: self.pose(node).and_then(|p| p.parent.clone()),
            warnings: self
                .warnings
                .iter()
                .filter(|w| w.node == node)
                .map(|w| w.warning.clone())
                .collect(),
            // An array's open ends are reported per member, so the report for
            // the node the caller named has to gather its members' too.
            dangling: self
                .dangling
                .iter()
                .filter(|d| d.node == node || member_of(&d.node) == Some(node))
                .cloned()
                .collect(),
            constraints: self
                .constraints
                .iter()
                .filter(|c| c.node == node || c.target_node == node)
                .cloned()
                .collect(),
        }
    }
}

/// The `#` spelling is [`NodePose::node`]'s contract, written in exactly one
/// other place ([`place`]); a member id is otherwise indistinguishable from any
/// other node id.
fn member_of(id: &str) -> Option<&str> {
    id.split_once('#').map(|(anchor, _)| anchor)
}

/// `collisions` (OBB against neighbours) and `span_exceeds` are not here:
/// both need a piece's *bounds*, which the
/// socket supply does not carry, and shipping them as fields that are always
/// empty would be a promise the type does not keep. They arrive with the
/// builder that can draw them.
#[derive(Clone, Debug)]
pub struct Placement {
    pub node: String,
    pub parent: Option<String>,
    pub warnings: Vec<Warning>,
    pub dangling: Vec<DanglingSocket>,
    pub constraints: Vec<ConstraintReport>,
}

/// Depth-first from the root with children in sibling order, so the output is
/// byte-identical across runs. A node the walk cannot reach is absent rather
/// than placed at the origin, and warned about as [`Warning::Unreachable`].
#[must_use]
pub fn resolve<S: NodeSockets + ?Sized>(graph: &VenueGraph, sockets: &S) -> ResolvedVenue {
    let children = graph.children();

    // What the loader decided, first: it happened first, and a row that never
    // became a node has no other way to be heard.
    let mut out = ResolvedVenue {
        warnings: graph.warnings.clone(),
        ..ResolvedVenue::default()
    };
    let Some(root) = graph.node(&graph.root) else {
        return out;
    };
    push_pose(
        &mut out,
        NodePose {
            node: root.id.clone(),
            kind: root.kind,
            catalog_ref: root.catalog_ref.clone(),
            label: root.label.clone(),
            parent: None,
            world: DMat4::IDENTITY,
            array_index: None,
            rides: false,
            params: root.params.clone(),
        },
    );
    // Open ends are collected in a second pass, not here: a socket is open
    // unless some relation accounts for it, and whether a far-end check
    // accounts for anything is only known once there are poses to measure it
    // against. What the walk owes that pass is each placed node and how many
    // members an array expanded to, in solve order.
    let mut visited: Vec<(&Node, u32)> = vec![(root, 0)];

    // Explicit stack rather than recursion: a corrupted graph must not blow the
    // real one, and the depth bound is the node count.
    //
    // Each entry carries what placing it needs — its edge, its parent's node
    // and its parent's world frame — rather than looking any of them up again.
    // A child is queued only by the step that placed its parent, so "the parent
    // is placed and its frame is known" is a property of the queue rather than
    // three fallible lookups the body has to cope with.
    let mut queue = Vec::new();
    push_children(&mut queue, &children, root, DMat4::IDENTITY, false);

    while let Some(step) = queue.pop() {
        let (node, edge, parent_node, parent_world) =
            (step.node, step.edge, step.parent, step.parent_world);
        let id = node.id.as_str();

        let hold = hold(sockets, parent_node, parent_world, &edge.attachment);
        let rides = step.rides || hold.moves || hold.missing.is_some();
        let seat = match &edge.attachment {
            Attachment::Free { at, geometry } => {
                let warning = geometry.clone().and_then(|link| match hold.missing {
                    Some(why) => Some(Warning::MissingGeometry { link, why }),
                    None => hold.moves.then_some(Warning::MovingGeometry(link)),
                });
                out.warnings.extend(warning.map(|warning| NodeWarning {
                    node: id.to_string(),
                    warning,
                }));
                Ok(Seat::Free(hold.frame * at.matrix()))
            }
            Attachment::Socket(mate) => match (
                graph.socket_on(parent_node, &mate.their_socket, sockets),
                find_socket(&sockets.sockets(node), &mate.my_socket),
            ) {
                (Some(host), Some(held)) => Ok(Seat::Mated {
                    parent_world,
                    placement: surface_placement(&mut out, node, mate, &host),
                    host,
                    held,
                }),
                (None, _) => Err(mate.their_socket.clone()),
                (Some(_), None) => Err(mate.my_socket.clone()),
            },
        };
        let (world, members) = match seat {
            Ok(seat) => place(&mut out, node, &edge.parent, &seat, rides),
            Err(missing) => {
                // The relation names a socket the geometry does not have: the
                // catalog dropped an entry, or a generator's parameters moved a
                // face. Land the node on its parent's origin and say so — a
                // piece in the wrong place is debuggable, one that vanished is
                // not.
                // A node whose geometry is not the geometry it names has no
                // socket to be missing: the `is_known` check below reports
                // that one cause, and naming a socket as well would be the
                // same fact told twice under two names.
                if sockets.is_known(node) {
                    out.warnings.push(NodeWarning {
                        node: id.to_string(),
                        warning: Warning::MissingSocket(missing),
                    });
                }
                push_pose(
                    &mut out,
                    NodePose {
                        node: id.to_string(),
                        kind: node.kind,
                        catalog_ref: node.catalog_ref.clone(),
                        label: node.label.clone(),
                        parent: Some(edge.parent.clone()),
                        world: parent_world,
                        array_index: None,
                        rides,
                        params: node.params.clone(),
                    },
                );
                (parent_world, 0)
            }
        };

        visited.push((node, members));
        if !sockets.is_known(node) {
            out.warnings.push(NodeWarning {
                node: node.id.clone(),
                warning: Warning::UnknownCatalogRef(node.catalog_ref.clone().unwrap_or_default()),
            });
        }

        // Depth-first: this node's children go on next, in id order.
        push_children(&mut queue, &children, node, world, rides);
    }

    out.constraints = graph
        .constraints
        .iter()
        .map(|c| evaluate_constraint(c, &out, graph, sockets))
        .collect();

    // Which sockets are spoken for, computed once over the whole graph: a
    // socket is open or it is not, and that is a property of the relations,
    // not of the order the walk reaches them in.
    let claimed = claimed_sockets(graph, &out.constraints);
    for (node, members) in visited {
        dangling_of(&mut out, node, members, sockets, &claimed);
    }

    for node in graph.nodes() {
        if !out.index.contains_key(&node.id) {
            out.warnings.push(NodeWarning {
                node: node.id.clone(),
                warning: Warning::Unreachable,
            });
        }
    }
    out
}

struct Walk<'a> {
    node: &'a Node,
    edge: &'a Edge,
    parent: &'a Node,
    parent_world: DMat4,
    rides: bool,
}

/// Queue `parent`'s children, in reverse id order so the stack pops them
/// forwards. The parent is placed by the time this is called, which is what
/// lets the frame travel with the child instead of being looked up.
fn push_children<'a>(
    queue: &mut Vec<Walk<'a>>,
    children: &BTreeMap<&'a str, Vec<(&'a Node, &'a Edge)>>,
    parent: &'a Node,
    parent_world: DMat4,
    rides: bool,
) {
    let Some(kids) = children.get(parent.id.as_str()) else {
        return;
    };
    queue.extend(kids.iter().rev().map(|(node, edge)| Walk {
        node,
        edge,
        parent,
        parent_world,
        rides,
    }));
}

fn push_pose(out: &mut ResolvedVenue, pose: NodePose) {
    out.index.insert(pose.node.clone(), out.poses.len());
    out.poses.push(pose);
}

/// An attachment with everything it names found, ready to be placed.
enum Seat {
    Mated {
        parent_world: DMat4,
        host: ResolvedSocket,
        held: ResolvedSocket,
        placement: SurfacePlacement,
    },
    /// The node's own world frame.
    Free(DMat4),
}

impl Seat {
    /// The pose of a `kind` seated here, `along` metres down the line an array
    /// spreads its members on: the host surface's `u`, or the node's own `+X`
    /// where there is no surface.
    fn pose(&self, kind: NodeKind, along: f64) -> DMat4 {
        match self {
            Seat::Mated {
                parent_world,
                host,
                held,
                placement,
            } => place_on(
                *parent_world,
                host,
                held,
                kind,
                SurfacePlacement {
                    u: placement.u + along,
                    ..*placement
                },
            ),
            Seat::Free(world) => *world * DMat4::from_translation(DVec3::X * along),
        }
    }
}

/// Where on `host` the node's parameters put it, its turn held to the joint's
/// freedom.
fn surface_placement(
    out: &mut ResolvedVenue,
    node: &Node,
    mate: &Mate,
    host: &ResolvedSocket,
) -> SurfacePlacement {
    let applied_roll = clamp_roll(mate.roll, host.roll);
    if (applied_roll - mate.roll).abs() > f64::EPSILON {
        out.warnings.push(NodeWarning {
            node: node.id.clone(),
            warning: Warning::RollClamped {
                requested: mate.roll,
                applied: applied_roll,
            },
        });
    }
    SurfacePlacement {
        u: node.params.get("u", 0.0),
        v: node.params.get("v", 0.0),
        yaw: applied_roll,
        trim: node.params.get("trim", 0.0),
    }
}

/// Returns the node's own world frame — what its children hang from — and
/// how many members it derived (0 for anything but an array).
fn place(
    out: &mut ResolvedVenue,
    node: &Node,
    parent: &str,
    seat: &Seat,
    rides: bool,
) -> (DMat4, u32) {
    // Every node gets its seat, arrays included. For an array that point
    // is its **anchor**: the seat its `span` is centred on, which is where a
    // single member would sit. It is a pose in its own right because the
    // members are derived from it and name it as their parent, and because the
    // row the caller placed is the row the report is about.
    let world = seat.pose(node.kind, 0.0);
    push_pose(
        out,
        NodePose {
            node: node.id.clone(),
            kind: node.kind,
            catalog_ref: node.catalog_ref.clone(),
            label: node.label.clone(),
            parent: Some(parent.to_string()),
            // The head's own turn rides on the pose and not on `world`: a
            // fixture's clamp does not move when its head pans, so what it
            // carries hangs off the mount frame, not off the aim.
            world: world * head_turn(node.kind, &node.params),
            array_index: None,
            rides,
            params: node.params.clone(),
        },
    );

    if node.kind != NodeKind::Array {
        return (world, 0);
    }
    let count = array_count(out, node);
    let span = node.params.get("span", 0.0);
    for i in 0..count {
        let offset = if count <= 1 {
            0.0
        } else {
            -span / 2.0 + span * f64::from(i) / f64::from(count - 1)
        };
        push_pose(
            out,
            NodePose {
                node: format!("{}#{i}", node.id),
                kind: node.kind,
                catalog_ref: node.catalog_ref.clone(),
                label: node.label.clone(),
                // The array node, not the array's own parent: a member is
                // derived from the generator, and the generator now has a
                // pose to be derived from.
                parent: Some(node.id.clone()),
                world: seat.pose(node.kind, offset),
                array_index: Some(i),
                rides,
                params: node.params.clone(),
            },
        );
    }
    (world, count)
}

/// The forward half of the pair whose inverse is [`invert_placement`], and the
/// only place the mate is written:
///
/// `parent_world . host_frame . T(u, v, 0) . T(lift) . Rz(yaw) . mate_suffix`
///
/// `(u, v)` are the room's plan on the host surface — `+u` stage right, `+v`
/// upstage — while `trim` runs along world up (see `trim_axis`). The offset and
/// the twist sit *between* the two frames, so the twist is the joint's rather
/// than the piece's own origin's.
///
/// Nothing here knows the held node's *box*. This lands the held **socket** on
/// the seat, which is all a mate is; seating a piece by its footprint centre
/// instead is [`crate::build`]'s job, and it does it by solving `(u, v)`
/// backwards from the pose this returns. That is why a piece whose held socket
/// is not at its own origin — a fixture's clamp, which sits on top of its
/// housing — lands correctly with no box: the offset is in the socket, and
/// the mate honours it.
#[must_use]
pub fn place_on(
    parent_world: DMat4,
    host: &ResolvedSocket,
    held: &ResolvedSocket,
    kind: NodeKind,
    placement: SurfacePlacement,
) -> DMat4 {
    // An Upright mate is framed by each piece's own up on *both* sides: a
    // rail's `end_b` frame is tangent-framed upside down (z=+X, x=Z makes
    // y=-Y), so a flip composed out of tangent frames flips the chain over on
    // exactly one of the two ends, whichever way the flip turns.
    let host_frame = if held.mode == SocketMode::Upright {
        socket_frame_upright(host)
    } else {
        socket_frame(host)
    };
    let host_world = parent_world * host_frame;
    let lift = trim_axis(host_world) * placement.trim;
    // The joint's hinge: `z` (the normal) for a face or an edge, but an
    // upright joint articulates about its own vertical — `y` in the upright
    // frame — the way a crowd barrier bends at a post.
    let turn = if held.mode == SocketMode::Upright {
        DMat4::from_rotation_y(placement.yaw)
    } else {
        DMat4::from_rotation_z(placement.yaw)
    };
    host_world
        * DMat4::from_translation(DVec3::new(placement.u, placement.v, 0.0) + lift)
        * turn
        * mate_suffix(kind, host_world, host, held)
}

/// `pan` and `tilt` are radians, off the mount normal, and they live on the
/// fixture node because a rest aim is *paperwork*: the socket a head hangs from
/// decides where it points by default, and pointing it somewhere else is a
/// value about that one light, not a change to the structure holding it. Baking
/// it into the pose here is what makes every consumer of a pose — the stored
/// rotation, `beam_direction`, the aim arrows, a POV camera — follow it with no
/// second path to keep in step.
///
/// The two factors are `fixture_kinematics`'s, read rather than restated: an
/// aim the solve and the beam math spell differently is a rig whose arrows lie.
fn head_turn(kind: NodeKind, params: &Params) -> DMat4 {
    if kind != NodeKind::Fixture {
        return DMat4::IDENTITY;
    }
    let (pan, tilt) = (params.get("pan", 0.0), params.get("tilt", 0.0));
    if pan == 0.0 && tilt == 0.0 {
        return DMat4::IDENTITY;
    }
    DMat4::from_mat3(crate::coords::swapped_basis(
        fixture_kinematics::articulation_basis_d(pan, tilt),
    ))
}

fn mount_of(kind: NodeKind, params: &Params, world: DMat4) -> DMat4 {
    world * head_turn(kind, params).inverse()
}

/// [`SocketMode::Face`] opposes the two normals (face-to-face contact);
/// [`SocketMode::Edge`] keeps the host's orientation and only translates —
/// two decks butted along an edge both stay upright.
/// [`SocketMode::Upright`] also opposes the normals, but by a half turn about
/// the joint frame's own vertical — a guardrail chained by either end keeps
/// its feet down, where the Face flip turned a same-name end mate over.
fn flip_for(mode: SocketMode) -> DMat4 {
    match mode {
        SocketMode::Edge => DMat4::IDENTITY,
        SocketMode::Face => DMat4::from_rotation_x(std::f64::consts::PI),
        SocketMode::Upright => DMat4::from_rotation_y(std::f64::consts::PI),
    }
}

/// A socket's local frame: origin at the socket, `+Z` its normal, `+X` its
/// tangent re-orthogonalized against the normal.
pub(crate) fn socket_frame(socket: &ResolvedSocket) -> DMat4 {
    let z = socket.normal.normalize_or_zero();
    let x = socket.tangent.normalize_or_zero();
    let x = (x - z * z.dot(x)).normalize_or_zero();
    let y = z.cross(x).normalize_or_zero();
    DMat4::from_cols(
        x.extend(0.0),
        y.extend(0.0),
        z.extend(0.0),
        socket.position.extend(1.0),
    )
}

/// `trim` is **how high it flies**, so it is world up wherever the surface
/// faces: a light on the grid rises the same 6 m a light on the deck does, and
/// nobody has to remember which way a host's normal points. `(u, v)` stay in
/// the surface's own plane, which is what makes them continuous over it.
///
/// A perfectly vertical surface has no "higher"; there `trim` is inert, which
/// is the same thing as saying a bolted joint has no lift.
fn trim_axis(host_world: DMat4) -> DVec3 {
    let local = glam::DMat3::from_mat4(host_world).transpose() * crate::snap::WORLD_UP;
    if local.z.abs() < VERTICAL_HOST_EPSILON {
        DVec3::ZERO
    } else {
        local
    }
}

/// Below this |cosine| between a host surface and world up, the surface is
/// vertical and `trim` has nothing to lift along.
const VERTICAL_HOST_EPSILON: f64 = 1e-9;

/// What turns the seat — the mate point, twisted and offset — into the node's
/// own pose. The fixed half of the mate, and the one place the two conventions
/// a node can have are written down.
///
/// A **piece** lands mesh-first: its held socket goes onto the host socket, the
/// two normals opposing (or not, in edge mode).
///
/// A **fixture** lands the same way, and that is the point: *beam = mount
/// normal* falls out of the ordinary face mate rather than being written here.
/// Its clamp socket faces `+Y` (see `crate::catalog::fixture_clamp`), so
/// opposing the normals turns the fixture's `-Y` — `-Z` once in data space,
/// the rest direction its stored `Mount` means — onto the host normal, and a
/// floor light points up while an under-truss light points down with no
/// per-fixture-type rest axis. The half turn used to be spelled `Rx(-90°)`
/// here, which also threw away the clamp's *position* and hung every housing
/// through the surface it was bolted to.
///
/// A piece resting on a **down-facing surface** *hangs* rather than turning
/// over: see [`hangs_under`]. A fixture is exempt — it has no up of its own,
/// only a beam, and the beam is the host normal either way, so it keeps the
/// flip on a grid exactly as it has it on a deck.
fn mate_suffix(
    kind: NodeKind,
    host_world: DMat4,
    host: &ResolvedSocket,
    held: &ResolvedSocket,
) -> DMat4 {
    if held.mode == SocketMode::Upright {
        // Both sides upright-framed — see `place_on` — so the half turn about
        // the joint's vertical opposes the normals and keeps feet down by
        // construction, whichever ends met.
        flip_for(held.mode) * socket_frame_upright(held).inverse()
    } else if kind != NodeKind::Fixture
        && hangs_under(host_world)
        && host.socket_type.kind() == SocketKind::Surface
    {
        socket_frame(held).inverse()
    } else {
        flip_for(held.mode) * socket_frame(held).inverse()
    }
}

/// A socket's frame built from its piece's own up rather than its authored
/// tangent: `+Z` the normal, `+Y` the piece's local up re-orthogonalized
/// against it, `+X` completing the right-handed set. The frame
/// [`SocketMode::Upright`] mates compose out of — both halves of the joint
/// agree on which way is up, so no end is special.
fn socket_frame_upright(socket: &ResolvedSocket) -> DMat4 {
    let up = DVec3::Y;
    // The hinge of an upright joint is vertical, so its normal is horizontal
    // by construction — flatten it. A deck's edge socket authors no normal
    // and inherits a diagonal one from its bbox anchor; taken literally it
    // laid the rail on the deck.
    let flat = |v: DVec3| (v - up * v.dot(up)).normalize_or_zero();
    let mut z = flat(socket.normal);
    // A vertical normal (a deck edge inherits `+Y` from its top-face anchor)
    // says nothing about which way is out; the bbox-derived `outward` does.
    if z.length_squared() < 0.5 {
        z = flat(socket.outward);
    }
    // Nothing horizontal at all: fall back to the authored tangent frame,
    // which is all the information there is.
    if z.length_squared() < 0.5 {
        return socket_frame(socket);
    }
    let y = up;
    let x = y.cross(z).normalize_or_zero();
    DMat4::from_cols(
        x.extend(0.0),
        y.extend(0.0),
        z.extend(0.0),
        socket.position.extend(1.0),
    )
}

/// The face mate opposes the two normals, which is what stands a deck up on the
/// floor — and, on a plane that faces down, what turns that deck upside down.
/// Nothing in a room is mounted upside down by being flown: a truss hung from
/// the grid has the same underside it had on the floor, which is the whole
/// reason `face_-y` can mean "hang them below, pointing down" on a stick
/// wherever that stick ended up. Dropping the half turn is what makes a piece's
/// own up stay world up on both kinds of surface, so a caller never has to know
/// which way the thing they hung it from was looking.
///
/// Asked of the host's **world** frame, not its local normal: "faces down" is a
/// fact about the room, and the same `face_-y` is the underside of a stick
/// lying flat and the side of one stood on end.
///
/// Restricted to [`SocketKind::Surface`] joints at the call site, and it has to
/// be: a **bolt** opposes its two ends by definition, so a truss end that
/// happens to face down is still a truss end. Without that gate a run built
/// downward out of a joint grew back up through the piece it left.
///
/// A fixture is excluded at the call site rather than here: it has no up to
/// preserve, and its beam *is* the host normal by construction. There is no
/// [`SocketMode`] gate either — an edge mate's [`flip_for`] is already the
/// identity, so the two branches agree wherever the mode would have mattered.
fn hangs_under(host_world: DMat4) -> bool {
    host_world.z_axis.truncate().dot(crate::snap::WORLD_UP) < 0.0
}

/// Returning the clamped value rather than an error is the point: a request for
/// a freedom a bolted joint does not have is not a reason to refuse the
/// placement, it is a number the joint answers differently.
fn clamp_roll(requested: f64, freedom: RollFreedom) -> f64 {
    match freedom {
        RollFreedom::Fixed => 0.0,
        RollFreedom::Free => requested,
        RollFreedom::Steps(degrees) if degrees > 0.0 => {
            let step = degrees.to_radians();
            (requested / step).round() * step
        }
        RollFreedom::Steps(_) => 0.0,
    }
}

fn array_count(out: &mut ResolvedVenue, node: &Node) -> u32 {
    let requested = node.params.get("count", 1.0);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let applied = requested.round().clamp(1.0, f64::from(MAX_ARRAY_COUNT)) as u32;
    if (f64::from(applied) - requested).abs() > 0.5 {
        out.warnings.push(NodeWarning {
            node: node.id.clone(),
            warning: Warning::ArrayCountClamped { requested, applied },
        });
    }
    applied
}

/// A joint claims **both** its halves — the child's `my_socket` and the host's
/// `their_socket`. A far-end check claims both of its **only once its target
/// resolves**: a check naming a node that is unreachable or gone accounts for
/// nothing that is in the room, and letting it close a socket would hide the
/// open end behind the paperwork that was supposed to explain it. Satisfied
/// and violated both claim — a violated end is a *measured* end, and the gap
/// is already reported as itself. Everything else a piece offers is open.
///
/// `reports` is [`resolve`]'s evaluation of `graph.constraints`, one for one
/// and in order, which is how a status pairs with the check it came from.
///
/// Keyed by the row that holds the relation, which for an array is its anchor.
/// The two relations an array can be named by — its own edge and a far-end
/// check — are properties of *every* copy: each member mates the same held
/// socket against the same host, so a claim on the anchor is one claim per
/// member ([`collect_dangling`] spends it that way). Nothing can claim one
/// member and not the rest: a member has no row to name, and the two writers
/// that could try are refused by [`EdgeError::ParentIsArray`] and
/// [`ConstraintError::TargetIsArray`].
fn claimed_sockets<'a>(
    graph: &'a VenueGraph,
    reports: &[ConstraintReport],
) -> BTreeSet<(&'a str, &'a str)> {
    let mut claimed = BTreeSet::new();
    for (child, edge) in &graph.edges {
        if let Some(mate) = edge.mate() {
            claimed.insert((child.as_str(), mate.my_socket.as_str()));
            claimed.insert((edge.parent.as_str(), mate.their_socket.as_str()));
        }
    }
    for (constraint, report) in graph.constraints.iter().zip(reports) {
        if report.status == ConstraintStatus::Dangling {
            continue;
        }
        claimed.insert((constraint.node.as_str(), constraint.my_socket.as_str()));
        claimed.insert((
            constraint.target_node.as_str(),
            constraint.target_socket.as_str(),
        ));
    }
    claimed
}

/// An array of three trusses has three sets of ends standing in the room, and
/// the anchor is a seat with no geometry: reporting the anchor once under-counts
/// by `members - 1` and names a node the builder cannot walk up to. Each member
/// spends the anchor's claims and no others — see [`claimed_sockets`] — so the
/// claim set is keyed by the anchor and the report by the member.
fn dangling_of<S: NodeSockets + ?Sized>(
    out: &mut ResolvedVenue,
    node: &Node,
    members: u32,
    sockets: &S,
    claimed: &BTreeSet<(&str, &str)>,
) {
    if node.kind == NodeKind::Array {
        for i in 0..members {
            collect_dangling(out, node, &format!("{}#{i}", node.id), sockets, claimed);
        }
        return;
    }
    collect_dangling(out, node, &node.id, sockets, claimed);
}

/// Only [`crate::sockets::Polarity::Neutral`] joints count: a deck's four
/// corners are not open ends for having nothing standing on them.
fn collect_dangling<S: NodeSockets + ?Sized>(
    out: &mut ResolvedVenue,
    node: &Node,
    as_node: &str,
    sockets: &S,
    claimed: &BTreeSet<(&str, &str)>,
) {
    for socket in sockets.sockets(node) {
        if socket.socket_type.polarity() != crate::sockets::Polarity::Neutral {
            continue;
        }
        if claimed.contains(&(node.id.as_str(), socket.name.as_str())) {
            continue;
        }
        out.dangling.push(DanglingSocket {
            node: as_node.to_string(),
            socket: socket.name.clone(),
            socket_type: socket.socket_type,
        });
    }
}

fn evaluate_constraint<S: NodeSockets + ?Sized>(
    constraint: &Constraint,
    resolved: &ResolvedVenue,
    graph: &VenueGraph,
    sockets: &S,
) -> ConstraintReport {
    let world_point = |node_id: &str, socket_name: &str| -> Option<DVec3> {
        let pose = resolved.pose(node_id)?;
        let node = graph.node(node_id)?;
        let socket = find_socket(&sockets_of(sockets, node), socket_name)?;
        Some(pose.world.transform_point3(socket.position))
    };
    let status = match (
        world_point(&constraint.node, &constraint.my_socket),
        world_point(&constraint.target_node, &constraint.target_socket),
    ) {
        (Some(a), Some(b)) => {
            let gap = a.distance(b);
            if gap <= CONSTRAINT_TOLERANCE_M {
                ConstraintStatus::Satisfied
            } else {
                ConstraintStatus::Violated { gap_m: gap }
            }
        }
        _ => ConstraintStatus::Dangling,
    };
    ConstraintReport {
        node: constraint.node.clone(),
        my_socket: constraint.my_socket.clone(),
        target_node: constraint.target_node.clone(),
        target_socket: constraint.target_socket.clone(),
        status,
    }
}

/// The inverse of [`place_on`], and the whole of what the
/// migration off `pos_*`/`rot_*` needs: an old row's world pose goes in, the
/// placement that lands the piece in the same spot comes out.
///
/// `held` is the socket on the piece that meets the surface, `host` the surface
/// socket in its own parent's frame; `parent_world` places that parent, and
/// `kind` picks which of the two mate conventions the pose is in (see
/// `mate_suffix`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SurfacePlacement {
    /// Metres along the host socket's tangent.
    pub u: f64,
    /// Metres along the host socket's bitangent.
    pub v: f64,
    /// Radians about the host socket's normal — the edge's `roll`.
    pub yaw: f64,
    /// Metres along **world up**, wherever the host surface faces (see
    /// `trim_axis`). `0` sits on the deck, `6.0` flies six metres above it,
    /// from the floor and from a down-facing grid alike.
    pub trim: f64,
}

impl SurfacePlacement {
    /// The two sockets seated on each other: no offset in the surface, no
    /// twist, no lift. [`place_on`] with this is the bare mate — the primitive
    /// [`crate::snap::solve_snap`] scores candidates over.
    pub const FLUSH: SurfacePlacement = SurfacePlacement {
        u: 0.0,
        v: 0.0,
        yaw: 0.0,
        trim: 0.0,
    };
}

/// Exact by construction for any pose the mate can produce, and the closest
/// placement — the twist about the normal, the offset in the plane — for one it
/// cannot. Read the residual by re-solving; the migration test does.
#[must_use]
pub fn invert_placement(
    world: DMat4,
    parent_world: DMat4,
    host: &ResolvedSocket,
    held: &ResolvedSocket,
    kind: NodeKind,
) -> SurfacePlacement {
    // `world = parent_world · host_frame · T · Rz · mate`, so
    // `T · Rz = (parent_world · host_frame)⁻¹ · world · mate⁻¹`.
    let host_world = parent_world * socket_frame(host);
    let seat = host_world.inverse() * world * mate_suffix(kind, host_world, host, held).inverse();
    let offset = seat.w_axis.truncate();
    // The offset is `u·x̂ + v·ŷ + trim·up`, with `up` the host frame's view of
    // world up. Its `z` component is trim's alone, because `x̂` and `ŷ` have
    // none — so the split is one division, not a least-squares fit.
    let up = trim_axis(host_world);
    let trim = if up.z.abs() < VERTICAL_HOST_EPSILON {
        0.0
    } else {
        offset.z / up.z
    };
    // `Rz(θ)` puts `(cos θ, sin θ, 0)` in its first column; reading the angle
    // off that column is exact for a pure twist and is the least-squares answer
    // for anything else.
    let yaw = seat.x_axis.y.atan2(seat.x_axis.x);
    SurfacePlacement {
        u: offset.x - trim * up.x,
        v: offset.y - trim * up.y,
        yaw,
        trim,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn a_wall_is_painted_within_what_paint_can_be() {
        let mut params = Params::default();
        assert_eq!(wall_shade(&params), WALL_SHADE);
        params.set(WALL_SHADE_PARAM, 0.5);
        assert_eq!(wall_shade(&params), 0.5);
        for (asked, limit) in [(-3.0, WALL_SHADES.start()), (9.0, WALL_SHADES.end())] {
            params.set(WALL_SHADE_PARAM, asked);
            assert_eq!(wall_shade(&params), *limit);
        }
    }

    #[derive(Default)]
    struct Table(HashMap<String, Vec<ResolvedSocket>>);

    impl Table {
        fn with(mut self, id: &str, sockets: Vec<ResolvedSocket>) -> Self {
            self.0.insert(id.to_string(), sockets);
            self
        }
    }

    impl NodeSockets for Table {
        /// Honest about its own contents, as the real supply is about the
        /// catalog: a ref this table does not hold is a ref whose geometry is
        /// not the geometry it names.
        fn is_known(&self, node: &Node) -> bool {
            node.catalog_ref
                .as_ref()
                .is_some_and(|id| self.0.contains_key(id))
        }

        fn sockets(&self, node: &Node) -> Vec<ResolvedSocket> {
            node.catalog_ref
                .as_ref()
                .and_then(|id| self.0.get(id))
                .cloned()
                .unwrap_or_default()
        }
    }

    fn socket(name: &str, ty: SocketType, position: DVec3, normal: DVec3) -> ResolvedSocket {
        ResolvedSocket {
            name: name.to_string(),
            socket_type: ty,
            position,
            normal,
            tangent: if normal.dot(DVec3::Y).abs() > 0.9 {
                DVec3::X
            } else {
                DVec3::Y.cross(normal).normalize()
            },
            mode: SocketMode::Face,
            outward: normal,
            roll: ty.roll(),
        }
    }

    fn deck() -> Vec<ResolvedSocket> {
        vec![
            socket(
                "bottom",
                SocketType::BottomMount,
                DVec3::new(0.0, -0.5, 0.0),
                DVec3::NEG_Y,
            ),
            socket(
                "top",
                SocketType::FloorTop,
                DVec3::new(0.0, 0.5, 0.0),
                DVec3::Y,
            ),
            socket(
                "edge_left",
                SocketType::FloorEdge,
                DVec3::new(-0.5, 0.5, 0.0),
                DVec3::NEG_X,
            ),
            socket(
                "edge_right",
                SocketType::FloorEdge,
                DVec3::new(0.5, 0.5, 0.0),
                DVec3::X,
            ),
        ]
    }

    fn truss() -> Vec<ResolvedSocket> {
        vec![
            socket(
                "base",
                SocketType::BottomMount,
                DVec3::new(0.0, -0.15, 0.0),
                DVec3::NEG_Y,
            ),
            socket(
                "end_a",
                SocketType::TrussEnd,
                DVec3::new(-0.5, 0.0, 0.0),
                DVec3::NEG_X,
            ),
            socket(
                "end_b",
                SocketType::TrussEnd,
                DVec3::new(0.5, 0.0, 0.0),
                DVec3::X,
            ),
        ]
    }

    /// A light, as the real supply shapes one: a single clamp facing `+Y` — at
    /// the surface it grips — a housing's worth above its own pivot. The
    /// standoff is what keeps the body out of the truss; the `+Y` normal is
    /// what turns the beam the other way, by the ordinary face mate.
    fn mover() -> Vec<ResolvedSocket> {
        vec![socket(
            "clamp",
            SocketType::EquipmentMount,
            DVec3::new(0.0, MOVER_STANDOFF, 0.0),
            DVec3::Y,
        )]
    }

    const MOVER_STANDOFF: f64 = 0.1;

    fn table() -> Table {
        Table::default()
            .with("deck", deck())
            .with("truss", truss())
            .with("mover", mover())
    }

    fn node(id: &str, kind: NodeKind, catalog_ref: &str) -> Node {
        Node {
            id: id.to_string(),
            kind,
            catalog_ref: Some(catalog_ref.to_string()),
            label: None,
            params: Params::default(),
        }
    }

    fn root() -> Node {
        Node {
            id: "venue".into(),
            kind: NodeKind::Venue,
            catalog_ref: None,
            label: None,
            params: Params::default(),
        }
    }

    fn on_floor(u: f64, v: f64, trim: f64) -> Params {
        let mut p = Params::default();
        p.set("u", u);
        p.set("v", v);
        p.set("trim", trim);
        p
    }

    fn floor_edge(yaw: f64) -> Edge {
        Edge::mated("venue", "bottom", FLOOR_SOCKET, yaw)
    }

    #[test]
    fn kind_names_round_trip() {
        for kind in NodeKind::ALL {
            assert_eq!(NodeKind::from_name(kind.as_str()), Some(kind));
        }
    }

    #[test]
    fn the_root_resolves_to_the_identity() {
        let graph = VenueGraph::new(root());
        let resolved = resolve(&graph, &table());
        assert_eq!(resolved.poses().count(), 1);
        assert_eq!(resolved.pose("venue").unwrap().world, DMat4::IDENTITY);
    }

    #[test]
    fn a_free_placement_lands_where_its_params_say() {
        let mut graph = VenueGraph::new(root());
        let mut deck_node = node("deck1", NodeKind::Stage, "deck");
        deck_node.params = on_floor(2.0, -3.0, 0.0);
        graph.insert(deck_node);
        graph
            .attach("deck1", floor_edge(0.0), &table())
            .expect("a deck bottom mates the floor");

        let resolved = resolve(&graph, &table());
        let pose = resolved.pose("deck1").expect("placed");
        // The bottom socket sits at y = -0.5 in the deck's own frame, so the
        // deck's origin lifts by half its height to put that socket on the
        // floor. `v` runs along the floor socket's bitangent, which is three
        // space `-Z` — see `floor_socket`.
        let origin = pose.world.transform_point3(DVec3::ZERO);
        assert!(
            origin.abs_diff_eq(DVec3::new(2.0, 0.5, 3.0), 1e-12),
            "landed at {origin:?}"
        );
    }

    #[test]
    fn free_placement_round_trips_through_the_solve() {
        for (u, v, yaw, trim) in [
            (0.0, 0.0, 0.0, 0.0),
            (2.5, -1.25, 0.7, 0.0),
            (-4.0, 6.0, -2.1, 3.5),
        ] {
            let mut graph = VenueGraph::new(root());
            let mut deck_node = node("deck1", NodeKind::Stage, "deck");
            deck_node.params = on_floor(u, v, trim);
            graph.insert(deck_node);
            graph.attach("deck1", floor_edge(yaw), &table()).unwrap();

            let resolved = resolve(&graph, &table());
            let world = resolved.pose("deck1").unwrap().world;
            let back = invert_placement(
                world,
                DMat4::IDENTITY,
                &floor_socket(),
                &find_socket(&deck(), "bottom").unwrap(),
                NodeKind::Stage,
            );
            assert!((back.u - u).abs() < 1e-9, "u: {back:?}");
            assert!((back.v - v).abs() < 1e-9, "v: {back:?}");
            assert!((back.trim - trim).abs() < 1e-9, "trim: {back:?}");
            assert!((back.yaw - yaw).abs() < 1e-9, "yaw: {back:?} wanted {yaw}");
        }
    }

    #[test]
    fn a_child_moves_with_its_parent() {
        let mut graph = VenueGraph::new(root());
        let mut deck_node = node("deck1", NodeKind::Stage, "deck");
        deck_node.params = on_floor(1.0, 0.0, 0.0);
        graph.insert(deck_node);
        graph.attach("deck1", floor_edge(0.0), &table()).unwrap();
        graph.insert(node("deck2", NodeKind::Stage, "deck"));
        graph
            .attach(
                "deck2",
                Edge::mated("deck1", "edge_left", "edge_right", 0.0),
                &table(),
            )
            .unwrap();

        let before = resolve(&graph, &table())
            .pose("deck2")
            .unwrap()
            .world
            .transform_point3(DVec3::ZERO);

        let mut moved = graph.clone();
        moved.nodes.get_mut("deck1").unwrap().params = on_floor(6.0, 0.0, 0.0);
        let after = resolve(&moved, &table())
            .pose("deck2")
            .unwrap()
            .world
            .transform_point3(DVec3::ZERO);
        assert!(
            (after - before).abs_diff_eq(DVec3::new(5.0, 0.0, 0.0), 1e-12),
            "{before:?} -> {after:?}"
        );
    }

    #[test]
    fn the_solve_is_deterministic() {
        let mut graph = VenueGraph::new(root());
        for id in ["c", "a", "b"] {
            let mut n = node(id, NodeKind::Stage, "deck");
            n.params = on_floor(1.0, 2.0, 0.0);
            graph.insert(n);
            graph.attach(id, floor_edge(0.0), &table()).unwrap();
        }
        let a = resolve(&graph, &table());
        let b = resolve(&graph, &table());
        let names =
            |r: &ResolvedVenue| -> Vec<String> { r.poses().map(|p| p.node.clone()).collect() };
        assert_eq!(names(&a), names(&b));
        assert_eq!(names(&a), ["venue", "a", "b", "c"]);
        for (x, y) in a.poses().zip(b.poses()) {
            assert_eq!(x.world.to_cols_array(), y.world.to_cols_array());
        }
    }

    #[test]
    fn depth_first_with_children_in_id_order() {
        let mut graph = VenueGraph::new(root());
        let mut z = node("z", NodeKind::Stage, "deck");
        z.params = on_floor(0.0, 0.0, 0.0);
        graph.insert(z);
        graph.attach("z", floor_edge(0.0), &table()).unwrap();
        for id in ["z_b", "z_a"] {
            graph.insert(node(id, NodeKind::Stage, "deck"));
            graph
                .attach(
                    id,
                    Edge::mated("z", "edge_left", "edge_right", 0.0),
                    &table(),
                )
                .unwrap();
        }
        let mut a = node("a", NodeKind::Stage, "deck");
        a.params = on_floor(9.0, 0.0, 0.0);
        graph.insert(a);
        graph.attach("a", floor_edge(0.0), &table()).unwrap();

        let order: Vec<String> = resolve(&graph, &table())
            .poses()
            .map(|p| p.node.clone())
            .collect();
        assert_eq!(order, ["venue", "a", "z", "z_a", "z_b"]);
    }

    #[test]
    fn a_cycle_is_refused_at_insert() {
        let mut graph = VenueGraph::new(root());
        for id in ["a", "b"] {
            graph.insert(node(id, NodeKind::Stage, "deck"));
        }
        graph.attach("a", floor_edge(0.0), &table()).unwrap();
        graph
            .attach(
                "b",
                Edge::mated("a", "edge_left", "edge_right", 0.0),
                &table(),
            )
            .unwrap();
        let err = graph
            .attach(
                "a",
                Edge::mated("b", "edge_left", "edge_right", 0.0),
                &table(),
            )
            .expect_err("a inside b inside a");
        assert_eq!(
            err,
            EdgeError::Cycle {
                child: "a".into(),
                parent: "b".into()
            }
        );
    }

    #[test]
    fn attaching_a_node_to_itself_is_a_cycle() {
        let mut graph = VenueGraph::new(root());
        graph.insert(node("a", NodeKind::Stage, "deck"));
        assert!(matches!(
            graph.attach(
                "a",
                Edge::mated("a", "edge_left", "edge_right", 0.0),
                &table(),
            ),
            Err(EdgeError::Cycle { .. })
        ));
    }

    #[test]
    fn the_root_cannot_be_attached() {
        let mut graph = VenueGraph::new(root());
        graph.insert(node("a", NodeKind::Stage, "deck"));
        assert_eq!(
            graph.attach("venue", floor_edge(0.0), &table()),
            Err(EdgeError::RootHasNoParent)
        );
    }

    #[test]
    fn polarity_refuses_two_receptacles() {
        let mut graph = VenueGraph::new(root());
        graph.insert(node("deck1", NodeKind::Stage, "deck"));
        // `top` is a `FloorTop`: female, a host only. It cannot be held.
        let err = graph
            .attach(
                "deck1",
                Edge::mated("venue", "top", FLOOR_SOCKET, 0.0),
                &table(),
            )
            .expect_err("two female sockets");
        assert_eq!(
            err,
            EdgeError::Polarity {
                held: SocketType::FloorTop,
                host: SocketType::Ground
            }
        );
    }

    #[test]
    fn polarity_refuses_two_different_joints() {
        let mut graph = VenueGraph::new(root());
        graph.insert(node("deck1", NodeKind::Stage, "deck"));
        graph.attach("deck1", floor_edge(0.0), &table()).unwrap();
        graph.insert(node("t", NodeKind::Run, "truss"));
        // A truss end is a `TrussEnd`; a deck edge is an `Edge`. Neutral both,
        // but not the same joint.
        assert_eq!(
            graph.attach(
                "t",
                Edge::mated("deck1", "end_a", "edge_right", 0.0),
                &table(),
            ),
            Err(EdgeError::Polarity {
                held: SocketType::TrussEnd,
                host: SocketType::FloorEdge
            })
        );
    }

    #[test]
    fn an_unknown_socket_is_refused_by_name() {
        let mut graph = VenueGraph::new(root());
        graph.insert(node("deck1", NodeKind::Stage, "deck"));
        assert_eq!(
            graph.attach(
                "deck1",
                Edge::mated("venue", "nope", FLOOR_SOCKET, 0.0),
                &table(),
            ),
            Err(EdgeError::MissingSocket {
                node: "deck1".into(),
                socket: "nope".into()
            })
        );
    }

    #[test]
    fn an_array_expands_at_solve() {
        let mut graph = VenueGraph::new(root());
        let mut deck_node = node("deck1", NodeKind::Stage, "deck");
        deck_node.params = on_floor(0.0, 0.0, 0.0);
        graph.insert(deck_node);
        graph.attach("deck1", floor_edge(0.0), &table()).unwrap();

        let mut array = node("bar", NodeKind::Array, "mover");
        array.params.set("count", 5.0);
        array.params.set("span", 4.0);
        graph.insert(array);
        graph
            .attach("bar", Edge::mated("deck1", "clamp", "top", 0.0), &table())
            .unwrap();

        let resolved = resolve(&graph, &table());
        let members: Vec<&NodePose> = resolved
            .poses()
            .filter(|p| p.array_index.is_some())
            .collect();
        assert_eq!(members.len(), 5);
        assert_eq!(
            members.iter().map(|m| m.node.as_str()).collect::<Vec<_>>(),
            ["bar#0", "bar#1", "bar#2", "bar#3", "bar#4"]
        );
        let xs: Vec<f64> = members
            .iter()
            .map(|m| m.world.transform_point3(DVec3::ZERO).x)
            .collect();
        for (i, x) in xs.iter().enumerate() {
            #[allow(clippy::cast_precision_loss)]
            let want = -2.0 + i as f64;
            assert!((x - want).abs() < 1e-12, "{i}: {x} wanted {want}");
        }
        // The array node itself is placed at its anchor — the seat the span
        // is centred on — so a successful array reports `ok` with a parent.
        let anchor = resolved.pose("bar").expect("the array node is placed");
        assert_eq!(anchor.array_index, None);
        assert!(anchor.world.transform_point3(DVec3::ZERO).x.abs() < 1e-12);
        let placement = resolved.placement("bar");
        assert_eq!(placement.parent.as_deref(), Some("deck1"));
        // Members are derived from the generator, so they name it as parent.
        assert!(members.iter().all(|m| m.parent.as_deref() == Some("bar")));
    }

    #[test]
    fn a_single_member_array_sits_on_the_mate_point() {
        let mut graph = VenueGraph::new(root());
        let mut deck_node = node("deck1", NodeKind::Stage, "deck");
        deck_node.params = on_floor(0.0, 0.0, 0.0);
        graph.insert(deck_node);
        graph.attach("deck1", floor_edge(0.0), &table()).unwrap();
        let mut array = node("bar", NodeKind::Array, "mover");
        array.params.set("count", 1.0);
        array.params.set("span", 4.0);
        graph.insert(array);
        graph
            .attach("bar", Edge::mated("deck1", "clamp", "top", 0.0), &table())
            .unwrap();
        let resolved = resolve(&graph, &table());
        let origin = |id: &str| {
            resolved
                .pose(id)
                .unwrap_or_else(|| panic!("{id} is placed"))
                .world
                .transform_point3(DVec3::ZERO)
        };
        // The lone member sits on the anchor, which is the whole meaning of
        // "centred on the mate point".
        assert!(origin("bar#0").abs_diff_eq(origin("bar"), 1e-12));
        assert!(origin("bar#0").x.abs() < 1e-12);
    }

    /// An array's members are derived at solve time and hold no rows, so there
    /// is no copy an edge could name: bolting to the anchor would seat one
    /// child on all three through the same socket and place it at a seat with
    /// no geometry.
    #[test]
    fn an_array_cannot_be_a_parent() {
        let mut graph = VenueGraph::new(root());
        let mut array = node("wall", NodeKind::Array, "truss");
        array.params = on_floor(0.0, 0.0, 0.0);
        array.params.set("count", 3.0);
        array.params.set("span", 4.0);
        graph.insert(array);
        graph
            .attach(
                "wall",
                Edge::mated("venue", "base", FLOOR_SOCKET, 0.0),
                &table(),
            )
            .unwrap();
        graph.insert(node("stick", NodeKind::Run, "truss"));

        let err = graph
            .attach(
                "stick",
                Edge::mated("wall", "end_a", "end_b", 0.0),
                &table(),
            )
            .expect_err("a stick was bolted to an array");
        assert_eq!(err, EdgeError::ParentIsArray("wall".into()));
        assert!(
            err.to_string().contains("`wall` is an array"),
            "the refusal names the array: {err}"
        );
        // Refused before any write: the stick still has no edge, and the
        // array's ends are still open.
        assert!(graph.edge("stick").is_none());
    }

    #[test]
    fn a_load_warning_reaches_the_solved_venue() {
        let mut graph = VenueGraph::new(root());
        // The dropped row is not a node, so its edge is not a relation — and
        // what stood on it has a parent that is not here.
        graph.warn("blob1", Warning::UnknownKind("blob".into()));
        graph.insert_placed(
            node("deck1", NodeKind::Stage, "deck"),
            Edge::mated("blob1", "bottom", "top", 0.0),
        );

        let resolved = resolve(&graph, &table());
        assert_eq!(
            resolved.warnings()[0].node,
            "blob1",
            "the warning names the row"
        );
        assert_eq!(
            resolved.warnings()[0].warning,
            Warning::UnknownKind("blob".into())
        );
        assert!(resolved.pose("blob1").is_none(), "no node, no pose");
        assert_eq!(
            resolved.placement("deck1").warnings,
            [Warning::Unreachable],
            "what hung off it is reported, not dropped"
        );
        assert_eq!(resolved.placement("blob1").warnings.len(), 1);
    }

    #[test]
    fn a_fixture_faces_out_of_its_mount() {
        let mut graph = VenueGraph::new(root());
        graph.insert(node("light", NodeKind::Fixture, "mover"));
        graph
            .attach(
                "light",
                Edge::mated("venue", "clamp", FLOOR_SOCKET, 0.0),
                &table(),
            )
            .unwrap();
        let resolved = resolve(&graph, &table());
        let pose = resolved.pose("light").unwrap();
        let (position, rot) = pose.data_basis();
        // `Mount::normal()` is `rotation * REST_AXIS`, and `REST_AXIS` is -Z.
        let normal = rot * DVec3::NEG_Z;
        assert!(
            normal.abs_diff_eq(DVec3::Z, 1e-12),
            "a floor light points {normal:?}, wanted +Z (up)"
        );
        // And it stands on the floor rather than half through it: the clamp is
        // the far end of the housing, so the pivot is a housing above the mark.
        assert!(
            (position.z - MOVER_STANDOFF).abs() < 1e-12,
            "at {position:?}"
        );
    }

    /// Measured against the beam math rather than against a written-out vector,
    /// so a sign flipped in either spelling parts the two.
    #[test]
    fn a_rest_aim_turns_the_beam_and_leaves_the_mount() {
        let solved = |pan_deg: f64, tilt_deg: f64| {
            let mut graph = VenueGraph::new(root());
            let mut light = node("light", NodeKind::Fixture, "mover");
            light.params = on_floor(1.0, 2.0, 6.0);
            light.params.set("pan", pan_deg.to_radians());
            light.params.set("tilt", tilt_deg.to_radians());
            graph.insert(light);
            graph
                .attach(
                    "light",
                    Edge::mated("venue", "clamp", RIG_SOCKET, 0.0),
                    &table(),
                )
                .unwrap();
            let resolved = resolve(&graph, &table());
            let (position, rot) = resolved.pose("light").unwrap().data_basis();
            (position, rot)
        };

        let (rest_position, rest_rot) = solved(0.0, 0.0);
        let rest = fixture_kinematics::Mount::from_frame(glam::Vec3::ZERO, rest_rot.as_mat3());
        for (pan, tilt) in [(0.0, 90.0), (35.0, 20.0), (-120.0, 45.0)] {
            let (position, rot) = solved(pan, tilt);
            assert!(
                position.abs_diff_eq(rest_position, 1e-12),
                "aim moved the mount to {position:?}"
            );
            let beam = (rot * DVec3::NEG_Z).as_vec3();
            let expected = fixture_kinematics::aim(
                &rest,
                &fixture_kinematics::Articulation::from_degrees(pan as f32, tilt as f32),
            );
            assert!(
                beam.abs_diff_eq(expected, 1e-6),
                "pan {pan} tilt {tilt}: solve says {beam:?}, beam math says {expected:?}"
            );
        }
    }

    #[test]
    fn a_flown_fixture_points_down() {
        let mut graph = VenueGraph::new(root());
        let mut light = node("light", NodeKind::Fixture, "mover");
        light.params = on_floor(1.0, 2.0, 6.0);
        graph.insert(light);
        graph
            .attach(
                "light",
                Edge::mated("venue", "clamp", RIG_SOCKET, 0.0),
                &table(),
            )
            .unwrap();
        let resolved = resolve(&graph, &table());
        let pose = resolved.pose("light").unwrap();
        let (position, rot) = pose.data_basis();
        assert!(
            (rot * DVec3::NEG_Z).abs_diff_eq(DVec3::NEG_Z, 1e-12),
            "a flown light points {:?}",
            rot * DVec3::NEG_Z
        );
        // `trim` still lifts: the grid's normal is down, so the mount rises —
        // and the pivot then hangs a housing *below* the plane the clamp grips,
        // which is the difference between a light on a truss and a light in it.
        assert!(
            (position.z - (6.0 - MOVER_STANDOFF)).abs() < 1e-12,
            "at {position:?}"
        );
    }

    #[test]
    fn a_sized_room_has_walls_that_face_in() {
        let (width, depth, height) = (10.0, 8.0, 5.0);
        let hang = |room: Node, face: &str, v: f64| {
            let mut graph = VenueGraph::new(room);
            let mut light = node("light", NodeKind::Fixture, "mover");
            light.params = on_floor(0.0, v, 0.0);
            graph.insert(light);
            graph
                .attach("light", Edge::mated("venue", "clamp", face, 0.0), &table())
                .map(|()| {
                    let (at, rot) = resolve(&graph, &table())
                        .pose("light")
                        .unwrap()
                        .data_basis();
                    (at, rot * DVec3::NEG_Z)
                })
        };
        let mut room = root();
        for (key, metres) in ROOM_PARAMS.into_iter().zip([width, depth, height]) {
            room.params.set(key, metres);
        }
        let near = |a: f64, b: f64| (a - b).abs() <= MOVER_STANDOFF + 1e-9;

        // Data space: `y` runs upstage, `z` is up.
        let (at, beam) = hang(room.clone(), "wall_back", 0.0).unwrap();
        assert!(
            near(at.y, depth / 2.0) && near(at.z, height / 2.0),
            "{at:?}"
        );
        assert!(
            beam.y < -0.99,
            "the back wall shines at the house: {beam:?}"
        );
        let (raised, _) = hang(room.clone(), "wall_back", 1.0).unwrap();
        assert!((raised.z - at.z - 1.0).abs() < 1e-9, "{at:?} to {raised:?}");

        for side in ["wall_left", "wall_right"] {
            let (at, beam) = hang(room.clone(), side, 0.0).unwrap();
            assert!(near(at.x.abs(), width / 2.0), "{side}: {at:?}");
            assert!(beam.x * at.x < 0.0, "{side} shines back across: {beam:?}");
        }
        let (left, _) = hang(room.clone(), "wall_left", 0.0).unwrap();
        let (right, _) = hang(room.clone(), "wall_right", 0.0).unwrap();
        assert!(left.x * right.x < 0.0, "the side walls face each other");

        assert!(hang(root(), "wall_back", 0.0).is_err());
    }

    #[test]
    fn a_constraint_reports_satisfied_violated_and_dangling() {
        let mut graph = VenueGraph::new(root());
        let mut a = node("a", NodeKind::Run, "truss");
        a.params = on_floor(0.0, 0.0, 0.0);
        graph.insert(a);
        graph
            .attach(
                "a",
                Edge::mated("venue", "base", FLOOR_SOCKET, 0.0),
                &table(),
            )
            .unwrap();
        graph.insert(node("b", NodeKind::Run, "truss"));
        graph
            .attach("b", Edge::mated("a", "end_a", "end_b", 0.0), &table())
            .unwrap();

        // b's far end meets its own near end's host — trivially satisfied by
        // pointing the check at the socket it is already bolted to.
        graph
            .constrain(
                Constraint {
                    node: "b".into(),
                    my_socket: "end_a".into(),
                    target_node: "a".into(),
                    target_socket: "end_b".into(),
                },
                &table(),
            )
            .unwrap();
        graph
            .constrain(
                Constraint {
                    node: "b".into(),
                    my_socket: "end_b".into(),
                    target_node: "a".into(),
                    target_socket: "end_a".into(),
                },
                &table(),
            )
            .unwrap();
        // Nothing called `ghost` exists: a stored row whose target was deleted
        // after it was written, which `constrain` refuses and the loader keeps.
        graph.load_constraint(Constraint {
            node: "b".into(),
            my_socket: "end_b".into(),
            target_node: "ghost".into(),
            target_socket: "end_a".into(),
        });

        let resolved = resolve(&graph, &table());
        let statuses: Vec<ConstraintStatus> =
            resolved.constraints().iter().map(|c| c.status).collect();
        assert_eq!(statuses[0], ConstraintStatus::Satisfied);
        assert!(matches!(statuses[1], ConstraintStatus::Violated { .. }));
        assert_eq!(statuses[2], ConstraintStatus::Dangling);
    }

    #[test]
    fn edge_mode_is_identity_not_a_flip() {
        // The TS docstrings claimed a 180° rotation about the host normal;
        // `flipFor()` returned identity. The code is what shipped.
        assert_eq!(flip_for(SocketMode::Edge), DMat4::IDENTITY);
        let face = flip_for(SocketMode::Face);
        assert!((face.y_axis.y + 1.0).abs() < 1e-12);
        assert!((face.z_axis.z + 1.0).abs() < 1e-12);
    }

    #[test]
    fn neither_half_of_a_mated_edge_is_dangling() {
        let mut graph = VenueGraph::new(root());
        let mut deck_a = node("deck_a", NodeKind::Stage, "deck");
        deck_a.params = on_floor(0.0, 0.0, 0.0);
        graph.insert(deck_a);
        graph.attach("deck_a", floor_edge(0.0), &table()).unwrap();
        graph.insert(node("deck_b", NodeKind::Stage, "deck"));
        graph
            .attach(
                "deck_b",
                Edge::mated("deck_a", "edge_left", "edge_right", 0.0),
                &table(),
            )
            .unwrap();

        let resolved = resolve(&graph, &table());
        let open: Vec<(&str, &str)> = resolved
            .dangling()
            .iter()
            .map(|d| (d.node.as_str(), d.socket.as_str()))
            .collect();
        assert_eq!(
            open,
            [("deck_a", "edge_left"), ("deck_b", "edge_right")],
            "a bolted edge is not an open one"
        );
    }

    fn a_run_of_two() -> VenueGraph {
        let mut graph = VenueGraph::new(root());
        let mut a = node("a", NodeKind::Run, "truss");
        a.params = on_floor(0.0, 0.0, 0.0);
        graph.insert(a);
        graph
            .attach(
                "a",
                Edge::mated("venue", "base", FLOOR_SOCKET, 0.0),
                &table(),
            )
            .unwrap();
        graph.insert(node("b", NodeKind::Run, "truss"));
        graph
            .attach("b", Edge::mated("a", "end_a", "end_b", 0.0), &table())
            .unwrap();
        graph
    }

    fn open_ends(graph: &VenueGraph) -> Vec<(String, String)> {
        resolve(graph, &table())
            .dangling()
            .iter()
            .map(|d| (d.node.clone(), d.socket.clone()))
            .collect()
    }

    /// A piece whose geometry is not the geometry it names is reported once.
    /// Such a piece has no socket to be missing either, so naming one as well
    /// would read as a second problem where there is one cause.
    #[test]
    fn an_unknown_catalog_ref_is_reported_once() {
        let mut graph = VenueGraph::new(root());
        let mut deck = node("deck", NodeKind::Stage, "deck");
        deck.params = on_floor(0.0, 0.0, 0.0);
        graph.insert(deck);
        graph.attach("deck", floor_edge(0.0), &table()).unwrap();
        // `insert_placed`, because this is the row that outlived its catalog
        // entry: it was admitted when it was written, and `attach` would
        // refuse it now.
        graph.insert_placed(
            node("ripped", NodeKind::Piece, "truss/ripped"),
            Edge::mated("deck", "end_a", "top", 0.0),
        );

        let resolved = resolve(&graph, &table());
        let said: Vec<&Warning> = resolved
            .warnings()
            .iter()
            .filter(|w| w.node == "ripped")
            .map(|w| &w.warning)
            .collect();
        assert_eq!(
            said,
            [&Warning::UnknownCatalogRef("truss/ripped".into())],
            "one cause, one warning"
        );
        assert!(
            resolved.pose("ripped").is_some(),
            "and the piece keeps a pose to be debugged from"
        );
    }

    /// A far end the builder wrote down is what a constraint says *instead of*
    /// a second parent, so it accounts for both sockets it names. It counts
    /// whether or not the ends meet: a violated check has measured them, and
    /// the gap is already reported as itself.
    #[test]
    fn a_constrained_far_end_is_not_dangling() {
        let mut graph = a_run_of_two();
        assert_eq!(
            open_ends(&graph),
            [("a".into(), "end_a".into()), ("b".into(), "end_b".into())],
            "the run starts with an end at each extreme"
        );

        graph
            .constrain(
                Constraint {
                    node: "b".into(),
                    my_socket: "end_b".into(),
                    target_node: "a".into(),
                    target_socket: "end_a".into(),
                },
                &table(),
            )
            .unwrap();

        let resolved = resolve(&graph, &table());
        assert!(
            matches!(
                resolved.constraints()[0].status,
                ConstraintStatus::Violated { .. }
            ),
            "the two ends are a metre apart, so the check resolved and failed"
        );
        assert!(
            open_ends(&graph).is_empty(),
            "a resolved check accounts for both ends it names: {:?}",
            open_ends(&graph)
        );
    }

    /// A check whose target does not resolve claims nothing. The node is
    /// gone, so the check describes no end that is in the room,
    /// and closing a socket on it would hide the open end behind the very
    /// paperwork that was meant to explain it.
    #[test]
    fn a_dangling_constraint_leaves_its_end_open() {
        let mut graph = a_run_of_two();
        let before = open_ends(&graph);

        graph.load_constraint(Constraint {
            node: "b".into(),
            my_socket: "end_b".into(),
            target_node: "ghost".into(),
            target_socket: "end_a".into(),
        });

        let resolved = resolve(&graph, &table());
        assert_eq!(
            resolved.constraints()[0].status,
            ConstraintStatus::Dangling,
            "nothing called `ghost` is in the venue"
        );
        assert_eq!(
            open_ends(&graph),
            before,
            "a check that resolved nothing closed nothing"
        );
    }

    /// An array's ends belong to its members, which hold no rows — so a check
    /// naming the anchor names one socket where the room has `count` of them,
    /// in either direction.
    #[test]
    fn a_constraint_cannot_name_an_array() {
        let mut graph = a_run_of_two();
        let mut array = node("wall", NodeKind::Array, "truss");
        array.params = on_floor(0.0, 0.0, 0.0);
        array.params.set("count", 3.0);
        array.params.set("span", 4.0);
        graph.insert(array);
        graph
            .attach(
                "wall",
                Edge::mated("venue", "base", FLOOR_SOCKET, 0.0),
                &table(),
            )
            .unwrap();
        let before = open_ends(&graph);

        let err = graph
            .constrain(
                Constraint {
                    node: "b".into(),
                    my_socket: "end_b".into(),
                    target_node: "wall".into(),
                    target_socket: "end_a".into(),
                },
                &table(),
            )
            .expect_err("a far end was pointed at an array");
        assert_eq!(err, ConstraintError::TargetIsArray("wall".into()));
        assert!(
            err.to_string().contains("`wall` is an array"),
            "the refusal names the array: {err}"
        );

        let err = graph
            .constrain(
                Constraint {
                    node: "wall".into(),
                    my_socket: "end_b".into(),
                    target_node: "b".into(),
                    target_socket: "end_b".into(),
                },
                &table(),
            )
            .expect_err("an array end was checked against a truss");
        assert_eq!(err, ConstraintError::NodeIsArray("wall".into()));

        assert!(graph.constraints().is_empty(), "refused before any write");
        assert_eq!(open_ends(&graph), before, "and nothing was accounted for");
    }

    /// A check names two sockets that exist and could meet. One that could not
    /// be met by any placement is a typo, and reporting it every solve as a
    /// gap would say the rig is wrong where the paperwork is.
    #[test]
    fn a_constraint_needs_two_sockets_that_could_mate() {
        let mut graph = a_run_of_two();
        graph.insert(node("mover", NodeKind::Fixture, "mover"));

        let check = |node: &str, my: &str, target: &str, theirs: &str| {
            VenueGraph::check_constraint(
                &graph,
                &Constraint {
                    node: node.into(),
                    my_socket: my.into(),
                    target_node: target.into(),
                    target_socket: theirs.into(),
                },
                &table(),
            )
            .expect_err("the check was admitted")
        };

        assert_eq!(
            check("ghost", "end_a", "a", "end_a"),
            ConstraintError::UnknownNode("ghost".into())
        );
        assert_eq!(
            check("a", "end_a", "ghost", "end_a"),
            ConstraintError::UnknownTarget("ghost".into())
        );
        assert_eq!(
            check("a", "end_z", "b", "end_b"),
            ConstraintError::MissingSocket {
                node: "a".into(),
                socket: "end_z".into()
            }
        );
        assert_eq!(
            check("a", "end_a", "b", "end_z"),
            ConstraintError::MissingTargetSocket {
                node: "b".into(),
                socket: "end_z".into()
            }
        );
        // A clamp is `Male`: it can be held, never hosted, so no placement of
        // the mover ever puts a truss end on it.
        assert_eq!(
            check("a", "end_a", "mover", "clamp"),
            ConstraintError::Polarity {
                held: SocketType::TrussEnd,
                host: SocketType::EquipmentMount
            }
        );
    }

    #[test]
    fn an_open_truss_end_is_dangling() {
        let mut graph = VenueGraph::new(root());
        let mut a = node("a", NodeKind::Run, "truss");
        a.params = on_floor(0.0, 0.0, 0.0);
        graph.insert(a);
        graph
            .attach(
                "a",
                Edge::mated("venue", "base", FLOOR_SOCKET, 0.0),
                &table(),
            )
            .unwrap();
        let resolved = resolve(&graph, &table());
        let names: Vec<&str> = resolved
            .dangling()
            .iter()
            .filter(|d| d.node == "a")
            .map(|d| d.socket.as_str())
            .collect();
        assert_eq!(names, ["end_a", "end_b"]);
        // The deck's `FloorTop` is female, so an empty deck top is not
        // "dangling" — nobody promised anything would stand on it.
        assert!(resolved.dangling().iter().all(|d| d.node != "venue"));
    }

    #[test]
    fn a_loop_of_loaded_rows_is_warned_about() {
        let mut graph = VenueGraph::new(root());
        let edge = |parent: &str| Edge::mated(parent, "bottom", "top", 0.0);
        graph.insert_placed(node("a", NodeKind::Stage, "deck"), edge("b"));
        graph.insert_placed(node("b", NodeKind::Stage, "deck"), edge("a"));
        let resolved = resolve(&graph, &table());
        assert!(resolved.pose("a").is_none() && resolved.pose("b").is_none());
        let unreached: Vec<&str> = resolved
            .warnings()
            .iter()
            .filter(|w| w.warning == Warning::Unreachable)
            .map(|w| w.node.as_str())
            .collect();
        assert_eq!(unreached, ["a", "b"]);
    }

    /// Every member is a real truss standing in the room; the anchor is a seat
    /// with no geometry. Reporting the anchor once under-counts the open ends
    /// by `members - 1` and names a node nobody can walk up to.
    #[test]
    fn an_array_reports_every_members_open_ends() {
        let mut graph = VenueGraph::new(root());
        let mut array = node("wall", NodeKind::Array, "truss");
        array.params = on_floor(0.0, 0.0, 0.0);
        array.params.set("count", 3.0);
        array.params.set("span", 4.0);
        graph.insert(array);
        graph
            .attach(
                "wall",
                Edge::mated("venue", "base", FLOOR_SOCKET, 0.0),
                &table(),
            )
            .unwrap();
        // One edge on the anchor would close one socket on every member, so
        // there is no such edge to write.
        graph.insert(node("stick", NodeKind::Run, "truss"));
        graph
            .attach(
                "stick",
                Edge::mated("wall", "end_a", "end_b", 0.0),
                &table(),
            )
            .expect_err("an array is not a host");

        let resolved = resolve(&graph, &table());
        let open: Vec<(&str, &str)> = resolved
            .dangling()
            .iter()
            .map(|d| (d.node.as_str(), d.socket.as_str()))
            .collect();
        assert_eq!(
            open,
            [
                ("wall#0", "end_a"),
                ("wall#0", "end_b"),
                ("wall#1", "end_a"),
                ("wall#1", "end_b"),
                ("wall#2", "end_a"),
                ("wall#2", "end_b"),
            ],
            "three trusses have three pairs of ends"
        );
        // The report for the call that made them gathers its members'.
        assert_eq!(resolved.placement("wall").dangling.len(), 6);
    }

    #[test]
    fn an_array_anchor_is_not_a_set_piece() {
        let mut graph = VenueGraph::new(root());
        let mut array = node("wall", NodeKind::Array, "truss");
        array.params = on_floor(0.0, 0.0, 0.0);
        array.params.set("count", 3.0);
        array.params.set("span", 4.0);
        graph.insert(array);
        graph
            .attach(
                "wall",
                Edge::mated("venue", "base", FLOOR_SOCKET, 0.0),
                &table(),
            )
            .unwrap();
        graph.insert_placed(
            node("light", NodeKind::Fixture, "mover"),
            Edge::mated("venue", "clamp", FLOOR_SOCKET, 0.0),
        );

        let resolved = resolve(&graph, &table());
        let drawn: Vec<&str> = resolved
            .poses()
            .filter(|p| p.is_set_piece())
            .map(|p| p.node.as_str())
            .collect();
        assert_eq!(
            drawn,
            ["wall#0", "wall#1", "wall#2"],
            "three trusses, not four; the room and the light are not set pieces"
        );
    }

    #[test]
    fn a_quarter_turn_joint_lands_a_roll_on_the_nearest_quarter() {
        let mut graph = VenueGraph::new(root());
        let mut a = node("a", NodeKind::Run, "truss");
        a.params = on_floor(0.0, 0.0, 0.0);
        graph.insert(a);
        graph
            .attach(
                "a",
                Edge::mated("venue", "base", FLOOR_SOCKET, 0.0),
                &table(),
            )
            .unwrap();
        graph.insert(node("b", NodeKind::Run, "truss"));
        graph
            .attach("b", Edge::mated("a", "end_a", "end_b", 1.0), &table())
            .unwrap();
        let resolved = resolve(&graph, &table());
        // 1 rad ≈ 57° asks for more than half a quarter: the joint answers
        // with the quarter itself.
        assert!(matches!(
            resolved.placement("b").warnings.as_slice(),
            [Warning::RollClamped { applied, .. }]
                if (applied - std::f64::consts::FRAC_PI_2).abs() < 1e-9
        ));
    }

    #[test]
    fn subtree_is_the_node_and_everything_under_it() {
        let mut graph = VenueGraph::new(root());
        for id in ["a", "b", "c"] {
            graph.insert(node(id, NodeKind::Stage, "deck"));
        }
        graph.attach("a", floor_edge(0.0), &table()).unwrap();
        for (child, parent) in [("b", "a"), ("c", "b")] {
            graph
                .attach(
                    child,
                    Edge::mated(parent, "edge_left", "edge_right", 0.0),
                    &table(),
                )
                .unwrap();
        }
        assert_eq!(graph.subtree("a"), ["a", "b", "c"]);
        assert_eq!(graph.subtree("c"), ["c"]);
        assert_eq!(graph.walk_from(["c", "a", "c"]), ["c", "a", "b"]);
    }

    /// Parents precede children whatever the ids sort as — `duplicate` replays
    /// this list one attach at a time and each step names its parent's copy,
    /// so a child sorted ahead of its parent used to be silently skipped.
    #[test]
    fn subtree_orders_parents_before_children_not_alphabetically() {
        let mut graph = VenueGraph::new(root());
        // The chain z -> m -> a: exactly backwards in sort order.
        for id in ["z", "m", "a"] {
            graph.insert(node(id, NodeKind::Stage, "deck"));
        }
        graph.attach("z", floor_edge(0.0), &table()).unwrap();
        for (child, parent) in [("m", "z"), ("a", "m")] {
            graph
                .attach(
                    child,
                    Edge::mated(parent, "edge_left", "edge_right", 0.0),
                    &table(),
                )
                .unwrap();
        }
        assert_eq!(graph.subtree("z"), ["z", "m", "a"]);
    }

    /// A rail chained by *either* end keeps its feet down. Rail ends mate in
    /// [`SocketMode::Upright`]: the flip is about the joint's own vertical,
    /// where the Face flip's turn about the horizontal tangent landed every
    /// same-name end mate upside down (and 1.1 m in the air, riding its own
    /// height through the flip).
    #[test]
    fn a_rail_chained_on_either_end_keeps_its_feet_down() {
        use crate::aabb::DAabb;
        use crate::sockets::{BboxAnchor, SocketDef, SocketMode, SocketType, resolve_socket};
        use glam::{DMat4, DVec3};
        let bbox = DAabb {
            min: DVec3::new(-1.05, 0.0, -0.4),
            max: DVec3::new(1.05, 1.1, 0.4),
        };
        let end = |name: &str, anchor, x: f64, normal| {
            resolve_socket(
                &SocketDef::new(name, SocketType::RailEnd, anchor)
                    .offset(DVec3::new(x, 0.0, 0.0))
                    .normal(normal)
                    .tangent(DVec3::Z)
                    .mode(SocketMode::Upright),
                &bbox,
            )
        };
        let a = end("end_a", BboxAnchor::Left, 0.012, DVec3::NEG_X);
        let b = end("end_b", BboxAnchor::Right, -0.012, DVec3::X);
        for (host, held, side, why) in [
            (&a, &b, -1.0, "held end_b onto host end_a"),
            (&a, &a, -1.0, "held end_a onto host end_a"),
            (&b, &a, 1.0, "held end_a onto host end_b"),
            (&b, &b, 1.0, "held end_b onto host end_b"),
        ] {
            let w = place_on(
                DMat4::IDENTITY,
                host,
                held,
                NodeKind::Piece,
                SurfacePlacement::FLUSH,
            );
            let up = w.y_axis.truncate();
            assert!(up.dot(DVec3::Y) > 0.99, "{why}: up went {up:?}");
            let origin = w.w_axis.truncate();
            assert!(
                origin.x * side > 1.0 && origin.y.abs() < 1e-9,
                "{why}: origin {origin:?} is not on the ground past the host's x={side} end"
            );
        }
    }
    #[test]
    fn a_rail_on_a_deck_edge_stands_upright_beside_it() {
        use crate::aabb::DAabb;
        use crate::sockets::{BboxAnchor, SocketDef, SocketMode, SocketType, resolve_socket};
        use glam::{DMat4, DVec3};
        let deck = DAabb {
            min: DVec3::new(-1.0, 0.0, -0.5),
            max: DVec3::new(1.0, 0.4, 0.5),
        };
        let edge = resolve_socket(
            &SocketDef::new("edge_left", SocketType::FloorEdge, BboxAnchor::TopLeft)
                .tangent(DVec3::Z)
                .mode(SocketMode::Edge),
            &deck,
        );
        let rail = DAabb {
            min: DVec3::new(-1.05, 0.0, -0.4),
            max: DVec3::new(1.05, 1.1, 0.4),
        };
        let end = resolve_socket(
            &SocketDef::new("end_b", SocketType::RailEnd, BboxAnchor::Right)
                .offset(DVec3::new(-0.012, 0.0, 0.0))
                .normal(DVec3::X)
                .tangent(DVec3::Z)
                .mode(SocketMode::Upright),
            &rail,
        );
        let w = place_on(
            DMat4::IDENTITY,
            &edge,
            &end,
            NodeKind::Piece,
            SurfacePlacement::FLUSH,
        );
        let up = w.y_axis.truncate();
        assert!(up.dot(DVec3::Y) > 0.99, "rail up went {up:?}");
        assert!(w.w_axis.y.abs() < 0.45, "rail floated to y={}", w.w_axis.y);
    }
}
