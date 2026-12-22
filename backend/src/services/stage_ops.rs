//! Every way a rig gets built — the stage page through
//! [`crate::dispatch::handlers::stage`], and an agent's Python cell through
//! [`crate::agent_execution::venue_host`] — bottoms out here. The two callers
//! differ only in what they hold: the page has an [`crate::dispatch::AppServices`],
//! the cell has a pool and a resources root. Neither has a verb of its own, which
//! is what makes "the agent calls the same resolver as the page" a fact about
//! the code rather than a promise in a doc.
//!
//! # What is a verb and what is a composition
//!
//! `attach`, `place_free`, `constrain`, `set_params` and
//! `delete_subtrees` each write one relation and re-solve. [`Stage::extend`] and
//! [`Stage::duplicate`] are **compositions** of those — an extend is an attach
//! plus, when the run bridges a measured gap, the far-end check that says so;
//! a duplicate is one attach per node of a subtree, parents rewritten to the
//! copies. They live here rather than in either caller because a composition
//! written twice is two rigs that differ in the case nobody tested.
//!
//! # Refusals and warnings
//!
//! Invalid requests, unsupported parameters and forbidden placements return
//! [`StageError::Refused`]. Conditions the resolver can represent without
//! rejecting the operation appear on the [`PlacementReport`]. Callers preserve
//! the operation's diagnostic so the same refusal has the same remedy in
//! Python and the native editor.

mod surface;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use glam::{DMat4, DVec3};
use luma_render::scene_desc::Model;
use luma_scene::asset::{AssetRef, Dimension, ModelRef};
use luma_scene::audience::{self, DressCode};
use luma_scene::build;
use luma_scene::catalog::VenueSockets;
use luma_scene::sockets::{ResolvedSocket, SocketType};
use luma_scene::venue::{
    sockets_of, Attachment, Constraint, Edge, Node, NodeKind, NodeSockets as _, Params,
    ResolvedVenue as Solved, SurfacePlacement, VenueGraph, FLOOR_SOCKET, SEAT_PARAMS,
};
use sqlx::SqlitePool;

use crate::database::local::venue_access::{Read, Refusal, VenueAccess, VenueResource, Write};
use crate::database::local::venue_graph as venue_graph_db;
use crate::models::distribute::{DistributeLayout, DistributeRefusal, DistributeReport};
use crate::models::fixtures::PatchedFixture;
use crate::models::venue_graph::{
    PlacementReport, Reach, ResolvedVenue, StageCatalog, VenueGraphRows, VenueNode,
};
use crate::services::{distribute as distribute_service, fixture_create, patch as patch_service};
use crate::stage_render::load_models;
use crate::sync::triggers::Attribution;
use crate::sync::venue_files::{VenueFileError, VenueFiles};
use crate::venue_graph;

/// What a venue file holding a GLB is kept as.
pub(crate) const MODEL_MEDIA_TYPE: &str = "model/gltf-binary";

/// The step a truss span is quantized to, in metres — the structural module the
/// whole authoring surface is on, named once in [`luma_scene::build`].
pub const LENGTH_STEP_M: f64 = luma_scene::build::MODULE_M;

pub const STUB_LENGTH_M: f64 = 0.5;

/// How far off the ray's line a socket may sit and still count as on the way:
/// the truss section's own half-width. A truss that would miss by more than its
/// own width is not on the way to anywhere.
const RAY_HALF_WIDTH_M: f64 = 0.15;

pub const TRUSS_STRAIGHT: &str = "truss/straight";

const RUN_NEAR_END: &str = "end_a";
const RUN_FAR_END: &str = "end_b";

#[must_use]
pub fn quantize_down(metres: f64) -> f64 {
    (metres / LENGTH_STEP_M).floor() * LENGTH_STEP_M
}

#[must_use]
pub fn quantize(metres: f64) -> f64 {
    (metres / LENGTH_STEP_M).round().max(1.0) * LENGTH_STEP_M
}

/// A **mirror**, spelled in the catalog's own names. Flipping a wing means
/// every relation inside it meets the room's other side, and the catalog
/// already says which side each socket is on: a deck's `corner_fl` faces
/// `corner_fr`, its `edge_left` faces `edge_right`, and a stick's `face_-z`
/// faces `face_+z`. A name with no side is its own mirror — a truss end and a
/// deck top are the same joint whichever way round the wing is.
///
/// There is no `mirror` *node kind* or *op*, so symmetry stays the builder's
/// job, and this is neither: it is how `duplicate(flip=true)` spells itself in
/// the one vocabulary the graph already has, so the copy is ordinary rows that
/// any other verb can edit afterwards.
#[must_use]
pub fn mirror_socket(name: &str) -> String {
    const PAIRS: [(&str, &str); 4] = [
        ("_fl", "_fr"),
        ("_bl", "_br"),
        ("left", "right"),
        ("-z", "+z"),
    ];
    for (a, b) in PAIRS {
        if name.contains(a) {
            return name.replace(a, b);
        }
        if name.contains(b) {
            return name.replace(b, a);
        }
    }
    name.to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StageError {
    /// The requested edit is invalid or unsupported. Preserve its explanation
    /// at every caller rather than replacing it with a generic failure.
    #[error("{0}")]
    Refused(String),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Internal(String),
}

impl From<String> for StageError {
    fn from(message: String) -> Self {
        StageError::Internal(message)
    }
}

impl From<VenueFileError> for StageError {
    fn from(error: VenueFileError) -> Self {
        match error {
            VenueFileError::Refused(refusal) => refusal.into(),
            VenueFileError::Invalid(why) => Self::Refused(why),
            error => Self::Internal(error.to_string()),
        }
    }
}

impl From<Refusal> for StageError {
    fn from(refusal: Refusal) -> Self {
        let message = refusal.to_string();
        match refusal {
            Refusal::NotFound => StageError::NotFound(message),
            Refusal::NotYours => StageError::Refused(message),
            Refusal::Failed(_) => StageError::Internal(message),
        }
    }
}

/// Deleting a fixture goes through the patch service, which has its own
/// taxonomy. Mapped rather than wrapped: the message on the wire is the patch
/// layer's own, and only the variant becomes this module's.
impl From<crate::services::patch::PatchError> for StageError {
    fn from(error: crate::services::patch::PatchError) -> Self {
        use crate::services::patch::PatchError;
        let message = error.to_string();
        match error {
            PatchError::OutOfRange { .. }
            | PatchError::Collision { .. }
            | PatchError::NoFootprint(_)
            | PatchError::Unpatched(_)
            | PatchError::Breaks(_)
            | PatchError::NoBreak { .. }
            | PatchError::Layout { .. } => StageError::Refused(message),
            PatchError::Database(_) => StageError::Internal(message),
        }
    }
}

type Result<T> = std::result::Result<T, StageError>;

fn floor_placement(placement: SurfacePlacement) -> Result<SurfacePlacement> {
    let SurfacePlacement { u, v, trim, yaw } = placement;
    if !yaw.is_finite()
        || [u, v, trim]
            .iter()
            .any(|n| !n.is_finite() || n.abs() > luma_scene::venue::MAX_OFFSET_M)
    {
        return Err(StageError::Refused(
            luma_scene::venue::TransformError::OutOfRange.to_string(),
        ));
    }
    Ok(placement)
}

/// Constructed per call rather than held: a verb is a transaction, and the
/// only state between two of them is the rows.
pub struct Stage<'a> {
    files: Option<&'a VenueFiles>,
    pool: &'a SqlitePool,
    /// The resources root; the mesh root the catalog resolves against is derived
    /// from it.
    resources_root: &'a Path,
    venue_id: &'a str,
    /// Who the verbs write for, and as part of what, when it is not the
    /// person alone: see [`VenueAccess::write_as`].
    attribution: Attribution<'a>,
}

/// What to change about an area the audience stands in: what is not given
/// stays as it is.
#[derive(Default)]
pub struct AreaChange<'a> {
    /// Its corners in plan, as `place` takes a point.
    pub outline: Option<&'a [[f64; 2]]>,
    pub height: Option<f64>,
    pub density: Option<f64>,
    /// `Some(None)` is the venue's own.
    pub dress: Option<Option<DressCode>>,
    pub phones: Option<f64>,
    pub label: Option<&'a str>,
}

/// A venue's audience.
pub struct Audience {
    pub dress: Option<DressCode>,
    /// How many ever take their phones out, 0 to 1.
    pub phones: f64,
    /// Each with what it is called.
    pub areas: Vec<(audience::Placed, Option<String>)>,
}

fn check_phones(share: f64) -> Result<()> {
    if (0.0..=1.0).contains(&share) {
        Ok(())
    } else {
        Err(StageError::Refused(format!(
            "a share of phones is 0 to 1, not {share}"
        )))
    }
}

impl<'a> Stage<'a> {
    #[must_use]
    pub fn new(pool: &'a SqlitePool, resources_root: &'a Path, venue_id: &'a str) -> Self {
        Self {
            pool,
            resources_root,
            venue_id,
            attribution: Attribution::PERSON,
            files: None,
        }
    }

    #[must_use]
    pub fn attributed(self, attribution: Attribution<'a>) -> Self {
        Self {
            attribution,
            ..self
        }
    }

    pub(crate) fn with_files(self, files: Option<&'a VenueFiles>) -> Self {
        Self { files, ..self }
    }

    pub async fn rows(&self) -> Result<VenueGraphRows> {
        let mut access = self.read().await?;
        Ok(venue_graph_db::get_graph(&mut access).await?)
    }

    pub async fn resolved(&self) -> Result<ResolvedVenue> {
        let mut access = self.read().await?;
        let solved = venue_graph::resolved(&mut access, self.resources_root).await?;
        Ok(ResolvedVenue::from(&solved))
    }

    /// The channel an agent reads after every mutation. It is the *relations*,
    /// not the metres — the sentence "the mover is on the downstage truss" that
    /// [`crate::venue_graph::tiles`] can only draw and a pose list cannot say at all.
    pub async fn describe(&self) -> Result<String> {
        let (graph, solved, supply) = self.survey(&Filter::default()).await?;
        Ok(describe(
            &graph,
            &ResolvedVenue::from(&solved),
            &build::Scene::new(&graph, &solved, &supply),
        ))
    }

    pub async fn summary(&self) -> Result<String> {
        let (graph, solved, supply) = self.survey(&Filter::default()).await?;
        Ok(summary(&graph, &solved, &supply))
    }

    /// A *socket* search, not a mesh raycast: what an extend wants to know is
    /// where the run could end, and the answer is a joint, not a triangle.
    ///
    /// A socket the node does not have measures `None`
    /// rather than failing, because "nothing is in the way" is the answer for
    /// every direction nothing is in the way of.
    pub async fn reach(&self, node_id: &str, socket: &str) -> Result<Option<Reach>> {
        let mut access = self.read().await?;
        let graph = venue_graph::graph(&mut access).await?;
        let solved = venue_graph::resolved(&mut access, self.resources_root).await?;
        let sockets = venue_graph::sockets(self.resources_root)?;
        Ok(cast(&graph, &solved, sockets, node_id, socket))
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn attach(
        &self,
        kind: &str,
        catalog_ref: Option<&str>,
        label: Option<&str>,
        parent_id: &str,
        my_socket: Option<&str>,
        their_socket: &str,
        yaw: f64,
        params: BTreeMap<String, f64>,
    ) -> Result<PlacementReport> {
        let mut access = self.write().await?;
        require_kind(kind)?;
        self.require_catalog_ref(catalog_ref)?;
        require_in_venue(&mut access, &[parent_id]).await?;
        // `derived` is whether the catalog picked the caller's half of the
        // joint rather than the caller naming it.
        let (my_socket, derived) = match my_socket {
            Some(name) => (name.to_string(), false),
            None => {
                let graph = venue_graph::graph(&mut access).await?;
                let socket = self.mating_socket(
                    &graph,
                    parent_id,
                    their_socket,
                    kind,
                    catalog_ref,
                    &params,
                )?;
                (socket, true)
            }
        };
        let edge = Edge::mated(
            parent_id.to_string(),
            my_socket.clone(),
            their_socket.to_string(),
            yaw,
        );
        let node_id = self
            .insert(&mut access, kind, catalog_ref, label, params, edge)
            .await?;
        let mut report = self.report(access, &node_id).await?;
        // The choice, said out loud. Picking the caller's half of the joint is
        // a convenience — `attach` scores socket *types*, so a piece with four
        // mating candidates gets whichever comes first, and a deck bolted on a
        // quarter turn round is indistinguishable in the report from the one
        // that was meant. Naming it is what lets a caller notice, without
        // making them name a socket they usually do not care about.
        if derived {
            report.warnings.push(format!(
                "`{node_id}` was bolted by its `{my_socket}` socket, the first that mates `{parent_id}.{their_socket}` — name `my_socket` to pick a different half of the joint"
            ));
        }
        Ok(report)
    }

    /// The floor and the grid are the venue root's own two surfaces, so a piece
    /// on the deck and a light in the air take the same path as a piece on a
    /// stage — there is no "unparented" branch to get wrong.
    #[allow(clippy::too_many_arguments)]
    pub async fn place_free(
        &self,
        kind: &str,
        catalog_ref: Option<&str>,
        label: Option<&str>,
        surface_node_id: Option<&str>,
        surface_socket: Option<&str>,
        my_socket: Option<&str>,
        u: f64,
        v: f64,
        yaw: f64,
        trim: f64,
        extra: BTreeMap<String, f64>,
    ) -> Result<PlacementReport> {
        let mut access = self.write().await?;
        require_kind(kind)?;
        self.require_catalog_ref(catalog_ref)?;
        let parent_id = match surface_node_id {
            Some(id) => {
                require_in_venue(&mut access, &[id]).await?;
                id.to_string()
            }
            None => venue_graph_db::root_id(&mut access)
                .await?
                .ok_or_else(|| StageError::NotFound("this venue has no graph root".into()))?,
        };
        let mut params = extra;
        params.insert("u".to_string(), u);
        params.insert("v".to_string(), v);
        params.insert("trim".to_string(), trim);
        let surface = surface_socket.unwrap_or(FLOOR_SOCKET);
        let my_socket = match my_socket {
            Some(name) => name.to_string(),
            None => self.seat_socket(kind, catalog_ref, &params)?,
        };
        let edge = Edge::mated(parent_id, my_socket, surface.to_string(), yaw);
        let node_id = self
            .insert(&mut access, kind, catalog_ref, label, params, edge)
            .await?;
        self.report(access, &node_id).await
    }

    /// Keep the GLB and seat its origin on the venue floor. Read
    /// once, so even an export over the source cannot change what we validated.
    pub(crate) async fn place_model(
        &self,
        files: &VenueFiles,
        path: &Path,
        label: Option<&str>,
        placement: SurfacePlacement,
    ) -> Result<PlacementReport> {
        let SurfacePlacement { u, v, trim, yaw } = floor_placement(placement)?;
        let owner = files.editor(self.venue_id).await?;
        let source = path.to_owned();
        let (bytes, omitted) = tokio::task::spawn_blocking(move || {
            let bytes = crate::sync::venue_files::read_file(&source).map_err(|e| e.to_string())?;
            crate::stage_render::models::validate(&bytes).map(|omitted| (bytes, omitted))
        })
        .await
        .map_err(|error| StageError::Internal(error.to_string()))?
        .map_err(|error| {
            StageError::Refused(format!("Cannot read {}: {error:#}", path.display()))
        })?;
        let staged = files.stage(std::io::Cursor::new(bytes)).await?;
        let catalog_ref = ModelRef::from(staged.hash.clone()).to_string();
        let name = crate::sync::venue_files::plain_name(&path.to_string_lossy());
        let mut access = self.write().await?;
        if access.principal() != owner {
            return Err(StageError::Refused(
                "The account changed during model import".into(),
            ));
        }
        let root = venue_graph_db::root_id(&mut access)
            .await?
            .ok_or_else(|| StageError::NotFound("this venue has no graph root".into()))?;
        // One transaction, with the file row queued before what names it.
        files
            .add(&mut access, staged, &name, MODEL_MEDIA_TYPE)
            .await?;
        let node_id = self
            .insert(
                &mut access,
                NodeKind::Piece.as_str(),
                Some(&catalog_ref),
                Some(label.unwrap_or(&name)),
                BTreeMap::from([("u".into(), u), ("v".into(), v), ("trim".into(), trim)]),
                Edge::mated(root, luma_scene::catalog::ORIGIN_SOCKET, FLOOR_SOCKET, yaw),
            )
            .await?;
        let mut report = self.report(access, &node_id).await?;
        report.warnings.extend(
            omitted
                .iter()
                .map(|omission| format!("`{name}` is drawn without {omission}")),
        );
        Ok(report)
    }

    /// Make the model a piece draws `metres` long in one `dimension`, in
    /// proportion and standing where it stood ([`Model::resize`]). Only this
    /// piece changes: not what hangs from it, nor others that draw the file.
    ///
    /// `was` is the `catalog_ref` whose size the person saw. Once the piece
    /// draws anything else the edit is refused, so it never undoes another.
    pub(crate) async fn resize_model(
        &self,
        files: &VenueFiles,
        node_id: &str,
        was: &str,
        dimension: Dimension,
        metres: f64,
    ) -> Result<PlacementReport> {
        let refused = |why: &str| StageError::Refused(why.into());
        let Some(AssetRef::Model(reference)) = AssetRef::parse(was) else {
            return Err(refused("only a model of the venue's own can be resized"));
        };
        // Measured before the write, which holds the library.
        let (mut models, _) = load_models(
            files,
            self.venue_id,
            BTreeSet::from([reference.file.clone()]),
        )
        .await;
        let glb = models
            .remove(&reference.file)
            .flatten()
            .ok_or_else(|| refused("the model cannot be read"))?;
        let mut model = Model::new(reference, Some(glb));
        let placement = model
            .resize(dimension, metres)
            .ok_or_else(|| refused("the model cannot be made that size"))?;

        let mut access = self.write().await?;
        let rows = venue_graph_db::get_graph(&mut access).await?;
        let mut node = rows
            .nodes
            .into_iter()
            .find(|node| node.id == node_id)
            .ok_or_else(|| StageError::NotFound(format!("node `{node_id}` does not exist")))?;
        if node.kind != NodeKind::Piece.as_str() {
            return Err(refused("only a set piece can be resized"));
        }
        if node.catalog_ref.as_deref() != Some(was) {
            return Err(refused("the model has changed since its size was read"));
        }
        let file = model.file;
        node.catalog_ref = Some(ModelRef { file, placement }.to_string());
        venue_graph_db::update_node(&mut access, &node).await?;
        self.report(access, node_id).await
    }

    /// A **check**, not an edge — it is evaluated after the solve and never
    /// takes part in it, which is how a bridging piece has one parent and still
    /// says where its other end belongs.
    ///
    /// Whether the ends actually *meet* is
    /// not an error — that is the satisfied / violated / dangling the report
    /// carries.
    pub async fn constrain(
        &self,
        node_id: &str,
        my_socket: &str,
        target_node: &str,
        target_socket: &str,
    ) -> Result<PlacementReport> {
        let mut access = self.write().await?;
        require_in_venue(&mut access, &[node_id, target_node]).await?;
        let mut graph = venue_graph::graph(&mut access).await?;
        let sockets = venue_graph::sockets(self.resources_root)?;
        graph
            .constrain(
                Constraint {
                    node: node_id.to_string(),
                    my_socket: my_socket.to_string(),
                    target_node: target_node.to_string(),
                    target_socket: target_socket.to_string(),
                },
                sockets,
            )
            .map_err(|e| StageError::Refused(e.to_string()))?;
        venue_graph_db::upsert_constraint(
            &mut access,
            node_id,
            my_socket,
            target_node,
            target_socket,
        )
        .await?;
        self.report(access, node_id).await
    }

    /// `yaw` is spelled as itself and lands on the edge, which is where the
    /// mate's turn about the shared normal lives. Other keys must be parameters
    /// consumed by this node's geometry; an unknown key is never a successful edit.
    pub async fn set_params(
        &self,
        node_id: &str,
        mut params: BTreeMap<String, f64>,
        label: Option<&str>,
        frame: Frame,
    ) -> Result<PlacementReport> {
        let mut access = self.write().await?;
        require_in_venue(&mut access, &[node_id]).await?;
        let graph = venue_graph::graph(&mut access).await?;
        parameter_edit(&graph, node_id, &params)?;
        if frame == Frame::Plan && (params.contains_key("u") || params.contains_key("v")) {
            let supply = venue_graph::sockets(self.resources_root)?;
            let (u, v) = surface_offset(
                &graph,
                supply,
                node_id,
                params.get("u").copied(),
                params.get("v").copied(),
            )?;
            params.insert("u".into(), u);
            params.insert("v".into(), v);
        }
        let (_, edge) = parameter_edit(&graph, node_id, &params)?;
        if params.remove("yaw").is_some() {
            let edge = edge.expect("parameter_edit validated the yaw edge");
            venue_graph_db::set_placement(&mut access, node_id, &edge).await?;
        }
        venue_graph_db::set_params(&mut access, node_id, &keep(params)).await?;
        if label.is_some() {
            venue_graph_db::set_label(&mut access, node_id, label).await?;
        }
        self.report(access, node_id).await
    }

    /// Take a parameter off nodes, which leaves each to what holds without.
    pub async fn clear_param(&self, node_ids: &[String], key: &str) -> Result<()> {
        let mut access = self.write().await?;
        let ids: Vec<&str> = node_ids.iter().map(String::as_str).collect();
        require_in_venue(&mut access, &ids).await?;
        let none = BTreeMap::from([(key.to_string(), None)]);
        for id in ids {
            venue_graph_db::set_params(&mut access, id, &none).await?;
        }
        venue_graph::commit_graph(access).await?;
        Ok(())
    }

    /// Give the room a size, `[width, depth, height]` in metres, or take it
    /// away. A room with a size has four walls to build on, around a floor
    /// centred on the venue's origin, and a ceiling at its height.
    pub async fn set_room(&self, size: Option<[f64; 3]>) -> Result<ResolvedVenue> {
        use luma_scene::venue::{ROOM_PARAMS, WALL_SOCKETS};
        let mut access = self.write().await?;
        let graph = venue_graph::graph(&mut access).await?;
        let root = graph.root().to_string();
        if let Some(size) = size {
            if let Some(side) = size
                .iter()
                .find(|m| !m.is_finite() || !(1.0..=500.0).contains(*m))
            {
                return Err(StageError::Refused(format!(
                    "a room's width, depth and height are each 1 to 500 metres, not {side}"
                )));
            }
        } else {
            let held = graph
                .relations()
                .filter(|(_, edge)| WALL_SOCKETS.iter().any(|wall| edge.is_on(&root, wall)))
                .count();
            if held > 0 {
                return Err(StageError::Refused(format!(
                    "{held} thing(s) hang on the walls: move or remove them first"
                )));
            }
        }
        let params = ROOM_PARAMS
            .into_iter()
            .enumerate()
            .map(|(i, key)| (key.to_string(), size.map(|size| size[i])))
            .collect();
        venue_graph_db::set_params(&mut access, &root, &params).await?;
        let solved = venue_graph::resolved(&mut access, self.resources_root).await?;
        let out = ResolvedVenue::from(&solved);
        venue_graph::commit_graph(access).await?;
        Ok(out)
    }

    /// Paint the room's walls and ceiling: `shade` is the share of light they
    /// send back, kept within [`luma_scene::venue::WALL_SHADES`].
    pub async fn set_wall_shade(&self, shade: f64) -> Result<()> {
        use luma_scene::venue::{WALL_SHADES, WALL_SHADE_PARAM};
        if !shade.is_finite() {
            return Err(StageError::Refused("a wall's shade is a number".into()));
        }
        let shade = shade.clamp(
            f64::from(*WALL_SHADES.start()),
            f64::from(*WALL_SHADES.end()),
        );
        let mut access = self.write().await?;
        let root = venue_graph::graph(&mut access).await?.root().to_string();
        let params = BTreeMap::from([(WALL_SHADE_PARAM.to_string(), Some(shade))]);
        venue_graph_db::set_params(&mut access, &root, &params).await?;
        venue_graph::commit_graph(access).await?;
        Ok(())
    }

    /// How people dress wherever an area has no code of its own. `None` leaves
    /// it to where the venue is.
    pub async fn set_dress(&self, dress: Option<DressCode>) -> Result<()> {
        let mut access = self.write().await?;
        let root = venue_graph::graph(&mut access).await?.root().to_string();
        let params = BTreeMap::from([(
            audience::DRESS_PARAM.to_string(),
            dress.map(DressCode::param),
        )]);
        venue_graph_db::set_params(&mut access, &root, &params).await?;
        venue_graph::commit_graph(access).await?;
        Ok(())
    }

    /// How many of the venue's people ever take their phones out, 0 to 1:
    /// everybody's, so no area keeps a share of its own.
    pub async fn set_phones(&self, share: f64) -> Result<()> {
        check_phones(share)?;
        let mut access = self.write().await?;
        let graph = venue_graph::graph(&mut access).await?;
        let said = |share| BTreeMap::from([(audience::PHONES_PARAM.to_string(), share)]);
        venue_graph_db::set_params(&mut access, graph.root(), &said(Some(share))).await?;
        for node in graph.nodes() {
            if audience::Area::of(node).is_some_and(|area| area.phones.is_some()) {
                venue_graph_db::set_params(&mut access, &node.id, &said(None)).await?;
            }
        }
        venue_graph::commit_graph(access).await?;
        Ok(())
    }

    /// Draw an area of the floor the audience stands in, or change the one
    /// `area` names.
    pub async fn set_audience(
        &self,
        area: Option<&str>,
        change: AreaChange<'_>,
    ) -> Result<PlacementReport> {
        let AreaChange {
            outline,
            height,
            density,
            dress,
            phones,
            label,
        } = change;
        let refused = |why: String| StageError::Refused(why);
        phones.map_or(Ok(()), check_phones)?;
        let mut access = self.write().await?;
        let graph = venue_graph::graph(&mut access).await?;
        let solved = luma_scene::venue::resolve(&graph, venue_graph::sockets(self.resources_root)?);
        let areas = audience::placed(&graph, |id| solved.pose(id).map(|pose| pose.world));
        let was = area
            .map(|id| {
                areas
                    .iter()
                    .find(|area| area.node == id)
                    .ok_or_else(|| refused(format!("`{id}` is not an audience area of this venue")))
            })
            .transpose()?;
        let outline = match (outline, was) {
            (Some(outline), _) => outline.iter().map(|&at| glam::DVec2::from(at)).collect(),
            (None, Some(was)) => was.area.outline.clone(),
            (None, None) => {
                return Err(refused(
                    "a new audience area needs an outline: its corners as (u, v)".into(),
                ))
            }
        };
        audience::check(&outline).map_err(|error| refused(error.to_string()))?;
        let density = density.unwrap_or_else(|| was.map_or(1.0, |was| was.area.density));
        if !(0.0..=1.0).contains(&density) {
            return Err(refused(format!("a density is 0 to 1, not {density}")));
        }
        let height = height.unwrap_or_else(|| was.map_or(0.0, |was| was.height));
        if !(0.0..=100.0).contains(&height) {
            return Err(refused(format!(
                "an audience area is 0 to 100 metres above the floor, not {height}"
            )));
        }
        let middle = audience::middle(&outline);
        let mut params = audience::Area {
            outline: outline.into_iter().map(|corner| corner - middle).collect(),
            density,
            dress: dress.unwrap_or_else(|| was.and_then(|was| was.area.dress)),
            phones: phones.or_else(|| was.and_then(|was| was.area.phones)),
        }
        .params();
        params.extend([
            ("u".to_string(), Some(middle.x)),
            ("v".to_string(), Some(middle.y)),
            ("trim".to_string(), Some(height)),
        ]);
        let edge = Edge::mated(
            graph.root(),
            luma_scene::catalog::ORIGIN_SOCKET,
            FLOOR_SOCKET,
            0.0,
        );
        let node_id = if let Some(was) = was {
            venue_graph_db::set_placement(&mut access, &was.node, &edge).await?;
            venue_graph_db::set_params(&mut access, &was.node, &params).await?;
            if label.is_some() {
                venue_graph_db::set_label(&mut access, &was.node, label).await?;
            }
            was.node.clone()
        } else {
            let name = match areas.len() {
                0 => "Audience".to_string(),
                others => format!("Audience {}", others + 1),
            };
            let params = params
                .into_iter()
                .filter_map(|(key, value)| Some((key, value?)))
                .collect();
            self.insert(
                &mut access,
                NodeKind::Piece.as_str(),
                Some(audience::AREA_REF),
                Some(label.unwrap_or(&name)),
                params,
                edge,
            )
            .await?
        };
        self.report(access, &node_id).await
    }

    /// Everywhere the audience stands, and what it is like.
    pub async fn audience(&self) -> Result<Audience> {
        let mut access = self.read().await?;
        let graph = venue_graph::graph(&mut access).await?;
        let solved = luma_scene::venue::resolve(&graph, venue_graph::sockets(self.resources_root)?);
        let areas = audience::placed(&graph, |id| solved.pose(id).map(|pose| pose.world));
        let root = graph.node(graph.root()).map(|root| &root.params);
        let dress = root.and_then(DressCode::of);
        let phones = root.and_then(audience::phones);
        let areas = areas
            .into_iter()
            .map(|area| {
                let label = graph.node(&area.node).and_then(|node| node.label.clone());
                (area, label)
            })
            .collect();
        Ok(Audience {
            dress,
            phones: phones.unwrap_or(audience::USUAL_PHONES),
            areas,
        })
    }

    /// Delete a selection of nodes and everything under them as one write: one
    /// solve, one commit, so a viewer sees the whole selection go at once.
    ///
    /// A light never exists without a place, so pulling a truss down takes its
    /// lights with it: [`fixture_create::delete`] is the one door that takes
    /// the patch row with the node. Undo is [`Self::restore`], which brings
    /// both back.
    ///
    /// An id this venue does not hold is satisfied rather than refused: a list
    /// taken before a delete names nodes that went with their parent, and
    /// passing over another venue's node deletes nothing of it.
    pub async fn delete_subtrees(&self, node_ids: &[String]) -> Result<ResolvedVenue> {
        let mut access = self.write().await?;
        let root = venue_graph_db::root_id(&mut access).await?;
        if root.is_some_and(|root| node_ids.contains(&root)) {
            return Err(StageError::Refused(
                "the venue root is the room itself and cannot be deleted".into(),
            ));
        }
        fixture_create::delete(&mut access, node_ids).await?;
        let solved = venue_graph::resolved(&mut access, self.resources_root).await?;
        let out = ResolvedVenue::from(&solved);
        venue_graph::commit_graph(access).await?;
        Ok(out)
    }

    /// `length_m` of `None` means "to whatever the ray found", which is the gap
    /// when it found something and [`STUB_LENGTH_M`] when it did not. A length
    /// **equal** to the gap bridges it: the run hangs off the socket it grew
    /// from and the socket it reaches is written down as a far-end
    /// [`Self::constrain`], so `dangling()` reports the joint rather than an
    /// open end. **Less** than the gap is a stub. **Greater** is the second
    /// and last hard error — it is what stops structure growing through
    /// structure.
    pub async fn extend(
        &self,
        node_id: &str,
        socket: &str,
        length_m: Option<f64>,
    ) -> Result<PlacementReport> {
        let mut access = self.write().await?;
        require_in_venue(&mut access, &[node_id]).await?;
        let graph = venue_graph::graph(&mut access).await?;
        let solved = venue_graph::resolved(&mut access, self.resources_root).await?;
        let sockets = venue_graph::sockets(self.resources_root)?;
        let reach = cast(&graph, &solved, sockets, node_id, socket);
        let length = match length_m {
            Some(metres) => quantize(metres),
            None => reach.as_ref().map_or(STUB_LENGTH_M, |r| r.gap_m),
        };
        if let Some(reach) = reach.as_ref() {
            if length > reach.gap_m + f64::EPSILON {
                return Err(StageError::Refused(format!(
                    "{length:.2} m is longer than the {:.2} m gap to {}.{} — extend to \
                     {:.2} m, or move what is in the way",
                    reach.gap_m, reach.node_id, reach.socket, reach.gap_m
                )));
            }
        }
        // Exactly the gap, and the far end is a **check**, not a second parent.
        let bridged = reach
            .filter(|r| (length - r.gap_m).abs() <= f64::EPSILON.max(1e-6))
            .map(|r| (r.node_id, r.socket));

        let edge = Edge::mated(
            node_id.to_string(),
            RUN_NEAR_END.to_string(),
            socket.to_string(),
            0.0,
        );
        let node = self
            .insert(
                &mut access,
                NodeKind::Run.as_str(),
                Some(TRUSS_STRAIGHT),
                None,
                BTreeMap::from([("span".to_string(), length)]),
                edge,
            )
            .await?;
        if let Some((target_node, target_socket)) = bridged {
            let mut graph = venue_graph::graph(&mut access).await?;
            let constraint = Constraint {
                node: node.clone(),
                my_socket: RUN_FAR_END.to_string(),
                target_node: target_node.clone(),
                target_socket: target_socket.clone(),
            };
            graph
                .constrain(constraint, sockets)
                .map_err(|e| StageError::Refused(e.to_string()))?;
            venue_graph_db::upsert_constraint(
                &mut access,
                &node,
                RUN_FAR_END,
                &target_node,
                &target_socket,
            )
            .await?;
        }
        self.report(access, &node).await
    }

    /// One [`Self::attach`] per node, root first, with each descendant's parent
    /// rewritten to whatever the root's copy became — so a wing arrives as
    /// ordinary rows that every other verb can edit afterwards. `flip` mirrors
    /// the copy's handedness: `u` changes sign (the only handed number in the
    /// vocabulary — `v` is across, `trim` is up, a span has no side), the roll
    /// negates, and **both** halves of every inner joint take their
    /// [`mirror_socket`] name, because a reflection turns the child over as
    /// well as the host.
    ///
    /// The copy is the whole subtree or nothing: a step that is refused fails
    /// the call, and the transaction rolls back every copy made before it.
    pub async fn duplicate(
        &self,
        node_id: &str,
        parent_id: &str,
        their_socket: &str,
        flip: bool,
    ) -> Result<PlacementReport> {
        let mut access = self.write().await?;
        require_in_venue(&mut access, &[node_id, parent_id]).await?;
        let graph = venue_graph::graph(&mut access).await?;
        let steps = duplicate_plan(&graph, node_id, parent_id, their_socket, flip)?;
        drop(graph);
        let copies = self.copy_steps(&mut access, steps, parent_id).await?;
        self.report(access, &copies[node_id]).await
    }

    /// Move or copy a floor-mounted model, everything hanging from it, and
    /// any independently placed floor lights named alongside it. The latter
    /// rotate about the model's origin, including their own facing.
    pub(crate) async fn assembly(
        &self,
        model: &str,
        lights: &[String],
        at: [f64; 3],
        yaw: Option<f64>,
        copy: bool,
    ) -> Result<Vec<String>> {
        let mut access = self.write().await?;
        let graph = venue_graph::graph(&mut access).await?;
        let root = graph.root();
        let floor = |id: &str| {
            graph
                .edge(id)
                .filter(|e| e.is_on(root, FLOOR_SOCKET))
                .and_then(|e| e.mate())
                .map(|m| m.roll)
                .ok_or_else(|| StageError::Refused(format!("{id} must stand on the venue floor")))
        };
        let seat =
            |node: &Node| DVec3::from_array(SEAT_PARAMS.map(|key| node.params.get(key, 0.0)));
        let Some(source) = graph
            .node(model)
            .filter(|n| n.kind == NodeKind::Piece && matches!(n.asset(), Some(AssetRef::Model(_))))
        else {
            return Err(StageError::Refused("Choose an imported model".into()));
        };
        let origin = seat(source);
        let old = floor(model)?;
        let turn = yaw.unwrap_or(old) - old;
        let rotation = glam::DQuat::from_rotation_z(turn);
        let mut steps = Vec::new();
        let mut ids = vec![model.to_owned()];
        let mut unique = BTreeSet::new();
        for id in lights {
            if !graph.node(id).is_some_and(|n| n.kind == NodeKind::Fixture) || !unique.insert(id) {
                return Err(StageError::Refused(format!(
                    "Expected a distinct fixture, got {id}"
                )));
            }
            ids.push(id.clone());
        }
        for id in &ids {
            let roll = floor(id)?;
            let node = graph
                .node(id)
                .ok_or_else(|| StageError::NotFound(id.clone()))?;
            let point = DVec3::from_array(at) + rotation * (seat(node) - origin);
            let [u, v, trim] = point.to_array();
            let placement = floor_placement(SurfacePlacement {
                u,
                v,
                trim,
                yaw: roll + turn,
            })?;
            let params: BTreeMap<_, _> = SEAT_PARAMS
                .map(str::to_owned)
                .into_iter()
                .zip([u, v, trim])
                .collect();
            if copy {
                let mut tree = duplicate_plan(&graph, id, root, FLOOR_SOCKET, false)?;
                if let Attachment::Socket(mate) = &mut tree[0].attachment {
                    mate.roll = placement.yaw;
                }
                tree[0].params.extend(params);
                steps.extend(tree);
            } else {
                let mut edge = graph.edge(id).unwrap().clone();
                if let Attachment::Socket(mate) = &mut edge.attachment {
                    mate.roll = placement.yaw;
                }
                venue_graph_db::set_placement(&mut access, id, &edge).await?;
                venue_graph_db::set_params(&mut access, id, &keep(params)).await?;
            }
        }
        if copy {
            let minted = self.copy_steps(&mut access, steps, root).await?;
            for id in &mut ids {
                *id = minted[id].clone();
            }
        }
        venue_graph::commit_graph(access).await?;
        Ok(ids)
    }

    async fn copy_steps(
        &self,
        access: &mut VenueAccess<'_, Write>,
        steps: Vec<CopyStep>,
        landing: &str,
    ) -> Result<HashMap<String, String>> {
        let patch = crate::database::local::fixtures::get_patched_fixtures(access).await?;
        let mut numbering = fixture_create::numbering(access).await?;
        let mut runs = std::collections::BTreeSet::new();
        let mut minted: HashMap<String, String> = HashMap::new();
        for step in steps {
            let parent = if let Some(copy) = minted.get(&step.parent) {
                copy.clone()
            } else if step.parent == landing {
                step.parent.clone()
            } else {
                return Err(StageError::Internal(format!(
                    "the copy of `{}` came before its parent's",
                    step.source
                )));
            };
            let edge = Edge {
                parent,
                sibling_order: step.sibling_order,
                attachment: step.attachment,
            };
            let copy = if step.kind == NodeKind::Fixture {
                let source = patch
                    .iter()
                    .find(|row| row.id == step.source)
                    .ok_or_else(|| {
                        StageError::Internal(format!("light `{}` has no patch row", step.source))
                    })?;
                let (copy, run) = self
                    .insert_light(
                        access,
                        &mut numbering,
                        source,
                        step.catalog_ref.as_deref(),
                        step.params,
                        edge,
                    )
                    .await?;
                runs.extend(run);
                copy
            } else {
                self.insert(
                    access,
                    step.kind.as_str(),
                    step.catalog_ref.as_deref(),
                    step.label.as_deref(),
                    step.params,
                    edge,
                )
                .await?
            };
            minted.insert(step.source, copy);
        }
        // A copy is for what its source is for, and is aimed at the copy of
        // the point where that was copied too.
        let rows = venue_graph_db::get_graph(access).await?;
        let copies = rows
            .nodes
            .iter()
            .filter_map(|source| Some((source, minted.get(&source.id)?)));
        for (source, copy) in copies.clone().filter(|(source, _)| source.role.is_some()) {
            venue_graph_db::set_role(access, copy, source.role).await?;
        }
        for (source, copy) in copies {
            if let Some(point) = &source.focus {
                let point = minted.get(point).unwrap_or(point);
                venue_graph_db::set_focus(access, copy, Some(point)).await?;
            }
        }
        // The copies' runs are addressed again now that every light exists,
        // as a distribution's is.
        let solved = venue_graph::resolved(access, self.resources_root).await?;
        for run in &runs {
            distribute_service::readdress_run(access, &solved, run).await?;
        }
        Ok(minted)
    }

    /// One verb, one transaction: the rows, the nodes, the edges and the
    /// addresses either all land or none do.
    ///
    /// A row that does not fit is **not** an
    /// error: it comes back as a report with `ok: false` and the length that
    /// would make it fit.
    #[allow(clippy::too_many_arguments)]
    pub async fn distribute(
        &self,
        host_node_id: Option<&str>,
        host_socket: Option<&str>,
        fixture_path: &str,
        mode_name: &str,
        count: usize,
        layout: DistributeLayout,
        label_prefix: Option<&str>,
    ) -> Result<Distributed> {
        let relative = confine(fixture_path)?;
        let mut access = self.write().await?;
        let (place, trim_m) = self
            .place_on_face(&mut access, host_node_id, host_socket, layout)
            .await?;
        let report = distribute_service::distribute(
            &mut access,
            self.resources_root,
            distribute_service::Request {
                host_node: place.host_node,
                host_socket: place.host_socket,
                fixture_path: relative,
                mode_name,
                count,
                layout: place.layout,
                across_m: place.across_m,
                trim_m,
                label_prefix,
                relay: &[],
            },
        )
        .await
        .map_err(StageError::Refused)?;

        // A refusal never reaches here with rows behind it, but it still opened
        // a transaction; committing an empty one is cheaper than branching.
        let patch = crate::database::local::fixtures::get_patched_fixtures(&mut access).await?;
        venue_graph::commit_graph(access).await?;
        Ok(Distributed { report, patch })
    }

    /// A layout as a place on one host face, and how high above it: a point
    /// in plan is put on the face here, for a new row and a moved light alike.
    async fn place_on_face<'h>(
        &self,
        access: &mut VenueAccess<'_, Write>,
        host_node: Option<&'h str>,
        host_socket: Option<&'h str>,
        layout: DistributeLayout,
    ) -> Result<(distribute_service::Place<'h>, f64)> {
        let (layout, across_m, trim_m) = match layout.on_face() {
            Ok((layout, across_m)) => (layout, across_m, 0.0),
            Err(point) => {
                let graph = venue_graph::graph(access).await?;
                let solved = venue_graph::resolved(access, self.resources_root).await?;
                let supply = venue_graph::sockets(self.resources_root)?;
                let (along, across) = build::Scene::new(&graph, &solved, supply)
                    .surface_point(
                        host_node.unwrap_or(graph.root()),
                        host_socket.unwrap_or(FLOOR_SOCKET),
                        [point.u, point.v],
                    )
                    .map_err(|refusal| StageError::Refused(refusal.to_string()))?;
                (
                    luma_scene::distribute::Layout::At(along),
                    across,
                    point.trim,
                )
            }
        };
        Ok((
            distribute_service::Place {
                host_node,
                host_socket,
                layout,
                across_m,
            },
            trim_m,
        ))
    }

    /// Move one light to a new place, keeping its id, its address and every
    /// group it is in.
    ///
    /// `to` is the host and face to hang it on (`None` for the room); leave
    /// `to` out and it stays on the face it has and moves along it, at the
    /// depth it had. A place that names no height keeps the light's own while
    /// it stays on its face. On a new face the light's turn and aim return to
    /// rest, and the answer says so.
    pub async fn move_light(
        &self,
        node_id: &str,
        to: Option<(Option<&str>, &str)>,
        layout: DistributeLayout,
    ) -> Result<Moved> {
        let mut access = self.write().await?;
        require_in_venue(&mut access, &[node_id]).await?;
        let graph = venue_graph::graph(&mut access).await?;
        let Some(edge) = graph.edge(node_id).cloned() else {
            return Err(StageError::Refused(format!(
                "`{node_id}` is not a placed light"
            )));
        };
        let own = |key: &str| {
            graph
                .node(node_id)
                .map_or(0.0, |node| node.params.get(key, 0.0))
        };
        let (across, trim) = (own("v"), own("trim"));
        let (host, socket) = match (to, edge.mate()) {
            (Some((host, socket)), _) => (host.map(str::to_string), socket.to_string()),
            (None, Some(mate)) => (
                (edge.parent != graph.root()).then_some(edge.parent.clone()),
                mate.their_socket.clone(),
            ),
            (None, None) => {
                return Err(StageError::Refused(format!(
                    "`{node_id}` hangs on no face to move along: name the face to hang it on"
                )))
            }
        };
        let stays = edge.is_on(host.as_deref().unwrap_or(graph.root()), &socket);
        drop(graph);
        let along_only = layout.on_face().is_ok();
        let (mut place, mut trim_m) = self
            .place_on_face(&mut access, host.as_deref(), Some(&socket), layout)
            .await?;
        if along_only && stays {
            trim_m = trim;
            if to.is_none() {
                place.across_m = across;
            }
        }
        if !matches!(place.layout, luma_scene::distribute::Layout::At(_)) {
            return Err(StageError::Refused(
                "a move puts one light in one place: give at=".into(),
            ));
        }
        let rehung =
            distribute_service::relocate(&mut access, self.resources_root, node_id, place, trim_m)
                .await
                .map_err(StageError::Refused)?;
        Ok(Moved {
            rehung,
            report: self.report(access, node_id).await?,
        })
    }

    /// Hang a placed node somewhere else, by a socket or by a transform,
    /// keeping its id, its children and, for a light, its address and groups.
    ///
    /// [`luma_scene::venue::LocalTransform::between`] gives the transform that
    /// moves a node to another parent without moving it in the room. What was
    /// said about the surface it hung on goes with that surface: on a socket it
    /// lands flush. A light keeps its rest aim, which is off its own mount.
    ///
    /// A change of attachment on the same host keeps its sibling position.
    pub async fn rehang(&self, node_id: &str, edge: Edge) -> Result<PlacementReport> {
        self.rehang_in(self.write().await?, node_id, edge).await
    }

    async fn rehang_in(
        &self,
        mut access: VenueAccess<'_, Write>,
        node_id: &str,
        mut edge: Edge,
    ) -> Result<PlacementReport> {
        require_in_venue(&mut access, &[node_id, &edge.parent]).await?;
        let graph = venue_graph::graph(&mut access).await?;
        if let Some(old) = graph.edge(node_id).filter(|old| old.parent == edge.parent) {
            edge.sibling_order = old.sibling_order;
        }
        let mut node = graph
            .node(node_id)
            .cloned()
            .ok_or_else(|| StageError::NotFound(format!("node `{node_id}` does not exist")))?;
        node.params = node
            .params
            .iter()
            .filter(|(key, _)| !SEAT_PARAMS.contains(key))
            .map(|(key, value)| (key.to_string(), value))
            .collect();
        self.admit(&mut access, node, &edge).await?;
        venue_graph_db::set_placement(&mut access, node_id, &edge).await?;
        venue_graph_db::check_geometry_links(&mut access)
            .await
            .map_err(StageError::Refused)?;
        let cleared = SEAT_PARAMS.map(|key| (key.to_string(), None)).into();
        venue_graph_db::set_params(&mut access, node_id, &cleared).await?;
        self.report(access, node_id).await
    }

    /// Move nodes that already hang by a transform, each still on its parent,
    /// as one edit. A node on a socket is refused: no socketed node becomes a
    /// free one here, which the server would not accept before format 8. One
    /// from a geometry of its parent stays on it, and is refused while that
    /// cannot be found: there is nothing to measure the move from.
    ///
    /// The report is about the last node named.
    pub async fn move_free(
        &self,
        moves: &[(String, luma_scene::venue::LocalTransform)],
    ) -> Result<PlacementReport> {
        let mut access = self.write().await?;
        let ids: Vec<&str> = moves.iter().map(|(id, _)| id.as_str()).collect();
        require_in_venue(&mut access, &ids).await?;
        let graph = venue_graph::graph(&mut access).await?;
        let supply = venue_graph::sockets(self.resources_root)?;
        for (node_id, transform) in moves {
            let mut edge = graph.edge(node_id).cloned();
            let Some(Attachment::Free { at, .. }) = edge.as_mut().map(|e| &mut e.attachment) else {
                return Err(StageError::Refused(format!(
                    "`{node_id}` is not held by a transform"
                )));
            };
            *at = *transform;
            let edge = edge.expect("it has an attachment");
            graph
                .check_edge(node_id, &edge, supply)
                .map_err(|e| StageError::Refused(e.to_string()))?;
            venue_graph_db::set_placement(&mut access, node_id, &edge).await?;
        }
        let Some(last) = ids.last() else {
            return Err(StageError::Refused("nothing to move".into()));
        };
        self.report(access, last).await
    }

    /// `member_node_id` names *any* fixture of the row; the row is derived —
    /// every fixture of the same model chained on the same host face — never
    /// stored, so there is no row id to go stale. The lights of the row stay
    /// the lights they were, in order along the face, so their groups, names,
    /// aim and addresses stay too: a larger count adds lights at the end and
    /// a smaller one takes them from it. A count that does not fit changes
    /// nothing.
    pub async fn redistribute(
        &self,
        member_node_id: &str,
        count: usize,
        layout: DistributeLayout,
    ) -> Result<Distributed> {
        let mut access = self.write().await?;
        require_in_venue(&mut access, &[member_node_id]).await?;
        let graph = venue_graph::graph(&mut access).await?;
        let (Some(edge), Some(NodeKind::Fixture)) = (
            graph.edge(member_node_id).cloned(),
            graph.node(member_node_id).map(|node| node.kind),
        ) else {
            return Err(StageError::Refused(
                "only a fixture's row can be redistributed".into(),
            ));
        };
        let Some(mate) = edge.mate() else {
            return Err(StageError::Refused(format!(
                "`{member_node_id}` hangs on no face, so it is in no row"
            )));
        };
        let rows = crate::database::local::fixtures::get_patched_fixtures(&mut access).await?;
        let Some(member) = rows.iter().find(|row| row.id == member_node_id) else {
            return Err(StageError::NotFound(format!(
                "`{member_node_id}` has no patch row"
            )));
        };
        let (path, mode) = (member.fixture_path.clone(), member.mode_name.clone());
        // The row keeps its own line and height: on a floor, the lights at
        // another depth are not in it and are left where they stand.
        let (across_m, trim_m) = graph.node(member_node_id).map_or((0.0, 0.0), |node| {
            (node.params.get("v", 0.0), node.params.get("trim", 0.0))
        });
        let mut siblings = graph.row_of(member_node_id, |node| {
            rows.iter()
                .any(|row| row.id == node.id && row.fixture_path == path)
        });
        siblings.sort_by(|a, b| a.params.get("u", 0.0).total_cmp(&b.params.get("u", 0.0)));
        let siblings: Vec<String> = siblings.into_iter().map(|node| node.id.clone()).collect();
        let (layout, _) = layout.on_face().map_err(|_| {
            StageError::Refused("a row is re-laid along its face, not at a point".into())
        })?;
        let host_node = (edge.parent != graph.root()).then_some(edge.parent.clone());
        drop(graph);
        let report = distribute_service::distribute(
            &mut access,
            self.resources_root,
            distribute_service::Request {
                host_node: host_node.as_deref(),
                host_socket: Some(&mate.their_socket),
                fixture_path: &path,
                mode_name: &mode,
                count,
                layout,
                across_m,
                trim_m,
                label_prefix: None,
                relay: &siblings,
            },
        )
        .await
        .map_err(StageError::Refused)?;
        if let Some(refusal) = &report.refusal {
            return Err(StageError::Refused(match refusal {
                DistributeRefusal::TooLong {
                    needed_m,
                    available_m,
                    ..
                } => format!(
                    "{count} do not fit: the face would need {needed_m:.2} m and has \
                     {available_m:.2} m"
                ),
                DistributeRefusal::Overlap { held_by, .. } => format!(
                    "the new row would overlap {}",
                    held_by
                        .iter()
                        .map(|occupied| occupied.label.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            }));
        }
        let patch = crate::database::local::fixtures::get_patched_fixtures(&mut access).await?;
        venue_graph::commit_graph(access).await?;
        Ok(Distributed { report, patch })
    }

    /// `patch` is the patch the snapshot was taken beside, so a verb that
    /// deleted lights can be undone: a fixture node the snapshot holds and the
    /// venue has lost comes back with its patch row from `patch`, and one the
    /// venue holds and the snapshot does not leaves with its patch row. A light
    /// in both keeps the patch row and the groups it has now, because a patch
    /// or group edit is not a stage edit; a light that returns is back in the
    /// groups it was in. One transaction: reconcile changed rows, preserving
    /// unchanged rows and their sync receipts, then re-solve.
    pub async fn restore(
        &self,
        rows: &VenueGraphRows,
        patch: &[PatchedFixture],
    ) -> Result<ResolvedVenue> {
        let mut access = self.write().await?;
        restore_rows(&mut access, rows, patch).await?;
        let solved = venue_graph::resolved(&mut access, self.resources_root).await?;
        let out = ResolvedVenue::from(&solved);
        venue_graph::commit_graph(access).await?;
        Ok(out)
    }

    /// Without this a typo is *placed*: the node has no geometry, the solve
    /// warns and carries on — which is right for a venue whose catalog entry
    /// went away — and the mistake surfaces two layers later as a renderer
    /// failing to open a mesh. A ref that was never in the catalog is not that
    /// case; it is the caller naming a piece that does not exist, and the only
    /// moment anyone can say so usefully is the call that made it.
    fn require_catalog_ref(&self, catalog_ref: Option<&str>) -> Result<()> {
        let Some(wanted) = catalog_ref else {
            return Ok(());
        };
        let catalog = catalog(self.resources_root)?;
        if catalog.pieces.iter().any(|p| p.catalog_ref == wanted) {
            return Ok(());
        }
        let stem = wanted.rsplit('/').next().unwrap_or(wanted).to_lowercase();
        let near: Vec<&str> = catalog
            .pieces
            .iter()
            .filter(|p| {
                p.catalog_ref.to_lowercase().contains(&stem)
                    || p.name.to_lowercase().contains(&stem)
            })
            .map(|p| p.catalog_ref.as_str())
            .take(3)
            .collect();
        Err(StageError::Refused(if near.is_empty() {
            format!("`{wanted}` is not in the catalog — read `catalog()` for what is")
        } else {
            format!(
                "`{wanted}` is not in the catalog; did you mean {}?",
                near.join(", ")
            )
        }))
    }

    /// A rule rather than a table. Every piece that can rest on something has
    /// an underside, and an underside is the socket whose outward normal points
    /// down in the piece's own frame — which is exactly what the catalog
    /// authors with `normal(NEG_Y)` on every `bottom`, `mount`, `base` and
    /// `seat` it declares. Deriving it is what keeps "put a deck on the floor"
    /// from requiring the caller to know that a deck's underside is spelled
    /// `bottom` and a stick's is spelled `seat`.
    ///
    /// The same answer serves the `rig` plane, which faces down: a piece hangs
    /// *under* a down-facing host rather than turning over
    /// (`luma_scene::venue`'s `hangs_under`), so its underside is the footing
    /// there too and a flown truss keeps the underside it had on the floor.
    fn seat_socket(
        &self,
        kind: &str,
        catalog_ref: Option<&str>,
        params: &BTreeMap<String, f64>,
    ) -> Result<String> {
        let supply = venue_graph::sockets(self.resources_root)?;
        let held = supply.sockets(&probe(kind, catalog_ref, params));
        held.iter()
            .filter(|s| s.socket_type.polarity().can_be_held())
            .min_by(|a, b| {
                a.normal
                    .dot(luma_scene::snap::WORLD_UP)
                    .total_cmp(&b.normal.dot(luma_scene::snap::WORLD_UP))
            })
            .map(|s| s.name.clone())
            .ok_or_else(|| {
                StageError::Refused(format!(
                    "nothing on `{}` can rest on a surface",
                    catalog_ref.unwrap_or(kind)
                ))
            })
    }

    /// The same predicate the snap search scores candidates with, so a joint
    /// the builder would have made by dragging is the joint this makes by
    /// naming — and a pair the catalog forbids is refused here with the pair
    /// named, rather than at `attach` with an empty socket name.
    fn mating_socket(
        &self,
        graph: &VenueGraph,
        parent_id: &str,
        their_socket: &str,
        kind: &str,
        catalog_ref: Option<&str>,
        params: &BTreeMap<String, f64>,
    ) -> Result<String> {
        let supply = venue_graph::sockets(self.resources_root)?;
        let node = graph
            .node(parent_id)
            .ok_or_else(|| StageError::NotFound(format!("`{parent_id}` is not in this venue")))?;
        let host = sockets_of(supply, node)
            .into_iter()
            .find(|s| s.name == their_socket);
        let host = host.ok_or_else(|| {
            StageError::Refused(format!("`{parent_id}` has no socket `{their_socket}`"))
        })?;
        supply
            .sockets(&probe(kind, catalog_ref, params))
            .iter()
            .find(|s| {
                s.socket_type.polarity().can_be_held() && s.socket_type.mates(host.socket_type)
            })
            .map(|s| s.name.clone())
            .ok_or_else(|| {
                StageError::Refused(format!(
                    "nothing on `{}` mates a `{}` socket like {parent_id}.{their_socket}",
                    catalog_ref.unwrap_or(kind),
                    host.socket_type.as_str()
                ))
            })
    }

    /// The conversion needs a write, so a read that finds an unconverted venue
    /// takes one, commits it, and then opens the snapshot. Ordinary reads —
    /// every one after the first — never take a write lock.
    async fn read(&self) -> Result<VenueAccess<'a, Read>> {
        Ok(VenueAccess::<Read>::read(self.pool, VenueResource::Venue(self.venue_id)).await?)
    }

    async fn write(&self) -> Result<VenueAccess<'a, Write>> {
        Ok(VenueAccess::<Write>::write_as(
            self.pool,
            VenueResource::Venue(self.venue_id),
            self.attribution,
        )
        .await?)
    }

    /// Every piece this
    /// module creates comes through here (a light through
    /// [`Self::insert_light`]), so "a node exists", "it has a place" and "its
    /// params were written" are one step. The joint is checked first, by
    /// [`Self::admit`].
    async fn insert(
        &self,
        access: &mut VenueAccess<'_, Write>,
        kind: &str,
        catalog_ref: Option<&str>,
        label: Option<&str>,
        params: BTreeMap<String, f64>,
        edge: Edge,
    ) -> Result<String> {
        let node_id = uuid::Uuid::new_v4().to_string();
        let node = Node {
            id: node_id.clone(),
            kind: NodeKind::from_name(kind)
                .ok_or_else(|| StageError::Refused(format!("`{kind}` is not a node kind")))?,
            catalog_ref: catalog_ref.map(str::to_string),
            label: label.map(str::to_string),
            params: params.iter().map(|(k, v)| (k.clone(), *v)).collect(),
        };
        self.admit(access, node, &edge).await?;
        venue_graph_db::insert_node_with_id(
            access,
            &node_id,
            kind,
            catalog_ref,
            label,
            Some(&edge),
        )
        .await?;
        if !params.is_empty() {
            venue_graph_db::set_params(access, &node_id, &keep(params)).await?;
        }
        Ok(node_id)
    }

    /// A light node never
    /// exists without its patch row, so a copy of one is a copy of both.
    ///
    /// Addressed as [`distribute_service::distribute`] addresses a new row:
    /// [`distribute_service::offer`] now, and the caller re-derives the run
    /// it returns once every copy exists. A copy of a light that is not
    /// patched is not patched either.
    async fn insert_light(
        &self,
        access: &mut VenueAccess<'_, Write>,
        numbering: &mut fixture_create::ModelNumbering,
        source: &PatchedFixture,
        catalog_ref: Option<&str>,
        params: BTreeMap<String, f64>,
        edge: Edge,
    ) -> Result<(String, Option<String>)> {
        let solved = venue_graph::resolved(access, self.resources_root).await?;
        let rows = crate::database::local::fixtures::get_patched_fixtures(access).await?;
        let run = distribute_service::run_of(&solved, &edge.parent);
        let channels = u16::try_from(source.num_channels)
            .map_err(|_| StageError::Internal(format!("`{}` has no channel count", source.id)))?;
        let footprint = if patch_service::one_address(source)?.is_none() {
            None
        } else {
            Some(distribute_service::offer(&solved, &rows, run.as_deref(), channels, 1)?[0])
        };
        let term = source
            .label
            .as_deref()
            .map(|label| fixture_create::ModelNumbering::term(label).unwrap_or(label));
        let fixture = fixture_create::create(
            access,
            numbering,
            fixture_create::NewFixture {
                manufacturer: &source.manufacturer,
                model: &source.model,
                mode_name: &source.mode_name,
                fixture_path: &source.fixture_path,
                catalog_ref,
                channels,
                footprint,
                pinned: false,
                name: fixture_create::Naming::Minted(term),
                placement: edge.clone(),
            },
        )
        .await?;
        let node = Node {
            id: fixture.id.clone(),
            kind: NodeKind::Fixture,
            catalog_ref: catalog_ref.map(str::to_owned),
            label: fixture.label.clone(),
            params: params.iter().map(|(k, v)| (k.clone(), *v)).collect(),
        };
        self.admit(access, node, &edge).await?;
        if !params.is_empty() {
            venue_graph_db::set_params(access, &fixture.id, &keep(params)).await?;
        }
        Ok((fixture.id, run))
    }

    /// Check that `node` may exist where `edge` hangs it, as it will be —
    /// its sockets and its size depend on its params. The joint is
    /// `luma_scene`'s own check: acyclic, both sockets present, polarities
    /// compatible. Then the body: it may touch what it hangs on and pass
    /// through nothing, which is what a plan and a preview were refused for,
    /// asked again here so no caller can write past it.
    async fn admit(
        &self,
        access: &mut VenueAccess<'_, Write>,
        node: Node,
        edge: &Edge,
    ) -> Result<()> {
        let supply = venue_graph::sockets(self.resources_root)?;
        let mut graph = venue_graph::graph(access).await?;
        let id = node.id.clone();
        let bounds = supply.bounds(&node);
        graph.insert(node);
        graph
            .attach(&id, edge.clone(), supply)
            .map_err(|e| StageError::Refused(e.to_string()))?;
        // A transform is where something already stands, in a rig somebody
        // else drew: overlapping boxes there are not a mistake to refuse.
        if edge.mate().is_none() {
            return Ok(());
        }
        let solved = luma_scene::venue::resolve(&graph, supply);
        let (Some(bounds), Some(pose)) = (bounds, solved.pose(&id)) else {
            return Ok(());
        };
        let scene = build::Scene::new(&graph, &solved, supply);
        // What hangs on the node moves with it, so it is not in its way.
        let own = graph.subtree(&id);
        let aside: Vec<&str> = own
            .iter()
            .chain([&edge.parent])
            .map(String::as_str)
            .collect();
        match scene.blocker(&pose.world, bounds, &aside) {
            Some((node, label)) => Err(StageError::Refused(
                build::Refusal::Collision { node, label }.to_string(),
            )),
            None => Ok(()),
        }
    }

    async fn report(
        &self,
        mut access: VenueAccess<'_, Write>,
        node_id: &str,
    ) -> Result<PlacementReport> {
        let solved = venue_graph::resolved(&mut access, self.resources_root).await?;
        let report = PlacementReport::of(node_id, &solved);
        venue_graph::commit_graph(access).await?;
        Ok(report)
    }
}

/// [`Stage::restore`] under a lease the caller holds, so a venue being created
/// from a template is filled in the transaction that creates it.
pub(crate) async fn restore_rows(
    access: &mut VenueAccess<'_, Write>,
    rows: &VenueGraphRows,
    patch: &[PatchedFixture],
) -> Result<()> {
    let nodes = parents_first(rows)
        .ok_or_else(|| StageError::Refused("the snapshot's rows do not form a graph".into()))?;
    let fixture = NodeKind::Fixture.as_str();
    let current = venue_graph_db::get_graph(access).await?;
    let held = |id: &str| current.nodes.iter().find(|node| node.id == id);

    // What the venue has and the snapshot does not. The patch rows of its
    // lights go first, so the addresses they free are free for the returning
    // ones; the nodes go last, because one may still carry a node that stays.
    let kept: BTreeSet<&str> = rows.nodes.iter().map(|node| node.id.as_str()).collect();
    let leaving: Vec<String> = parents_first(&current)
        .unwrap_or_else(|| current.nodes.iter().collect())
        .into_iter()
        .filter(|node| node.kind != "venue" && !kept.contains(node.id.as_str()))
        .map(|node| node.id.clone())
        .collect();
    for id in &leaving {
        crate::database::local::fixtures::delete_fixture(access, id).await?;
    }
    let mut patched = patch_service::occupancy(access).await?;

    // New rows in and changed rows (placements included) back to what they
    // were, a parent before what hangs on it: the server refuses a row written
    // under a parent it still has as deleted.
    for node in nodes.into_iter().filter(|node| node.kind != "venue") {
        if let Some(old) = held(&node.id) {
            if old != node {
                venue_graph_db::update_node(access, node).await?;
            }
            continue;
        }
        if node.kind != fixture {
            venue_graph_db::insert_node_with_id(
                access,
                &node.id,
                &node.kind,
                node.catalog_ref.as_deref(),
                node.label.as_deref(),
                node.placement.as_ref(),
            )
            .await?;
            continue;
        }
        let row = patch.iter().find(|row| row.id == node.id).ok_or_else(|| {
            StageError::Refused(format!(
                "`{}` is a light whose patch row is gone, and the snapshot does not carry it",
                node.id
            ))
        })?;
        fixture_create::restore(access, &mut patched, row, node).await?;
        // Its groups went with it, so they come back with it.
        for membership in rows.memberships.iter().filter(|m| m.fixture_id == node.id) {
            crate::database::local::groups::restore_membership(access, membership).await?;
        }
    }
    venue_graph_db::delete_nodes(access, &leaving).await?;

    // Read again: the deletes took their params and constraints with them.
    let current = venue_graph_db::get_graph(access).await?;
    let held: HashMap<&str, &VenueNode> = current
        .nodes
        .iter()
        .map(|node| (node.id.as_str(), node))
        .collect();
    // Every role before any focus. A focus that stays is set too: its point
    // may not be one any more.
    for node in &rows.nodes {
        if held.get(node.id.as_str()).and_then(|old| old.role) != node.role {
            venue_graph_db::set_role(access, &node.id, node.role).await?;
        }
    }
    for node in &rows.nodes {
        let held = held
            .get(node.id.as_str())
            .and_then(|old| old.focus.as_ref());
        if held.is_some() || node.focus.is_some() {
            venue_graph_db::set_focus(access, &node.id, node.focus.as_deref()).await?;
        }
    }
    venue_graph_db::check_geometry_links(access)
        .await
        .map_err(StageError::Refused)?;
    for node in &rows.nodes {
        let desired = rows.params.get(&node.id);
        let existing = current.params.get(&node.id);
        let mut changes = BTreeMap::new();
        for (key, value) in desired.into_iter().flatten() {
            if existing.and_then(|params| params.get(key)) != Some(value) {
                changes.insert(key.clone(), Some(*value));
            }
        }
        for key in existing.into_iter().flatten().map(|(key, _)| key) {
            if !desired.is_some_and(|params| params.contains_key(key)) {
                changes.insert(key.clone(), None);
            }
        }
        if !changes.is_empty() {
            venue_graph_db::set_params(access, &node.id, &changes).await?;
        }
    }
    for constraint in &current.constraints {
        if !rows
            .constraints
            .iter()
            .any(|row| row.node_id == constraint.node_id && row.my_socket == constraint.my_socket)
        {
            venue_graph_db::delete_constraint(access, &constraint.node_id, &constraint.my_socket)
                .await?;
        }
    }
    for constraint in &rows.constraints {
        if !current.constraints.contains(constraint) {
            venue_graph_db::upsert_constraint(
                access,
                &constraint.node_id,
                &constraint.my_socket,
                &constraint.target_node,
                &constraint.target_socket,
            )
            .await?;
        }
    }
    Ok(())
}

/// The rows' nodes, a parent before everything that hangs on it, and last the
/// ones that never reach the root. `None` if the rows are not a graph.
fn parents_first(rows: &VenueGraphRows) -> Option<Vec<&VenueNode>> {
    let graph = rows.to_graph()?;
    if graph
        .relations()
        .any(|(node, edge)| node.kind == NodeKind::Layer && edge.parent != graph.root())
    {
        return None;
    }
    let walk = graph.subtree(graph.root());
    let place: HashMap<&str, usize> = walk.iter().map(String::as_str).zip(0..).collect();
    let mut nodes: Vec<&VenueNode> = rows.nodes.iter().collect();
    nodes.sort_by_key(|node| place.get(node.id.as_str()).copied().unwrap_or(usize::MAX));
    Some(nodes)
}

/// They are one pair of numbers
/// with two honest readings, so every writer says which it means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Frame {
    /// As stored: metres along and across the host face, in the face's own
    /// directions. What a joint solved from a pose hands back.
    Stored,
    /// Stage metres from the host's footprint centre, in the room's
    /// directions: what `place`'s `at=` means.
    Plan,
}

pub struct Moved {
    /// The light now hangs on a different face, so its turn and aim are back
    /// at rest.
    pub rehung: bool,
    pub report: PlacementReport,
}

/// The **actual** landing, not the request echoed back — that is the whole of
/// what stops drift accumulating across a chain.
pub struct Built {
    pub node_id: String,
    pub at: build::Footprint,
    pub tip: Option<build::Tip>,
    pub announce: Vec<String>,
    pub report: PlacementReport,
}

/// Positions are world footprint centres in stage coordinates. A free place
/// uses that plan centre directly; hosted placement uses host-local offsets.
/// Centre height differs from bottom clearance, and an axis-aligned bounding
/// span differs from construction length. Face and tip directions are stage
/// vectors, matching the write verbs.
pub struct NodeView {
    pub id: String,
    pub kind: String,
    pub catalog_ref: Option<String>,
    /// The catalog's short name for the piece, where it still has one.
    pub short: Option<String>,
    pub label: Option<String>,
    /// The node it is bolted to, or `None` for a piece on the room itself.
    pub host: Option<String>,
    pub at: build::Footprint,
    pub origin: [f64; 3],
    /// The node's own `trim` parameter in metres: bottom clearance for a free
    /// piece, lift off the mounting surface for a hosted one. Not `at.z`,
    /// which is the centre height.
    pub trim: f64,
    /// The outward normal of the face it sits on — for a light, the beam it
    /// leaves at rest.
    pub face: Option<[f64; 3]>,
    pub tips: Vec<build::Tip>,
    pub member_count: usize,
}

impl NodeView {
    pub(crate) fn json(&self) -> serde_json::Value {
        serde_json::json!({
            "id": self.id, "kind": self.kind, "catalogRef": self.catalog_ref,
            "short": self.short, "label": self.label, "host": self.host,
            "origin": self.origin, "at": self.at.at, "z": self.at.z, "trim": self.trim, "size": self.at.size,
            "face": self.face, "member_count": self.member_count,
            "tips": self.tips.iter().map(|tip| serde_json::json!({
                "node": tip.node, "socket": tip.socket,
                "direction": tip.direction, "at": tip.at,
            })).collect::<Vec<_>>(),
        })
    }
}

/// Absent fields do not narrow, so the empty filter is "everything placed".
#[derive(Default)]
pub struct Filter {
    /// The nodes named outright. `None` narrows nothing; `Some(empty)` is an
    /// explicitly empty selection and matches **nothing** — a caller that
    /// selected no nodes asked about no nodes, and answering with the whole
    /// venue is how a rig gets measured against a span it does not have.
    pub ids: Option<Vec<String>>,
    pub kind: Option<String>,
    /// A glob against the label: `*`, `?`, and literals. A bare name with no
    /// metacharacter also matches every label it begins as a word —
    /// `"wash"` finds `wash 1` … `wash 8`, `"Totem"` finds `Totem L`.
    pub label: Option<String>,
    /// Only what hangs off this node, at any depth.
    pub on: Option<String>,
    /// `(u_min, v_min, u_max, v_max)` in the facade frame, against the
    /// footprint centre. Inclusive at both edges.
    pub region: Option<[f64; 4]>,
}

impl Filter {
    fn matches(&self, view: &NodeView, under: Option<&std::collections::BTreeSet<String>>) -> bool {
        if let Some(ids) = &self.ids {
            if !ids.iter().any(|id| *id == view.id) {
                return false;
            }
        }
        if let Some(kind) = &self.kind {
            if view.kind != *kind {
                return false;
            }
        }
        if let Some(pattern) = &self.label {
            let label = view.label.as_deref().unwrap_or_default();
            if !label_matches(pattern, label) {
                return false;
            }
        }
        if let Some(under) = under {
            if !under.contains(&view.id) {
                return false;
            }
        }
        if let Some([u0, v0, u1, v1]) = self.region {
            let (u, v) = (view.at.at[0], view.at.at[1]);
            if u < u0.min(u1) || u > u0.max(u1) || v < v0.min(v1) || v > v0.max(v1) {
                return false;
            }
        }
        true
    }
}

/// A glob is a glob. A **bare** name — no metacharacter — also matches every
/// label it begins as a whole word: `distribute(label="wash")` names eight
/// fixtures `wash 1` … `wash 8`, a pair is `Totem L` and `Totem R`, and nobody
/// who asked for "wash" or "Totem" meant only the node spelled exactly that.
/// `"wash"` does not match `"washer"`.
fn label_matches(pattern: &str, label: &str) -> bool {
    if glob_matches(pattern, label) {
        return true;
    }
    if pattern.contains(['*', '?']) {
        return false;
    }
    let rest = label.to_lowercase();
    let Some(rest) = rest.strip_prefix(&pattern.to_lowercase()) else {
        return false;
    };
    rest.starts_with([' ', '_', '-'])
        || (!rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()))
}

/// `*` and `?` against a label. Written here rather than pulled in because a
/// glob crate for two metacharacters is a dependency for a `match`.
fn glob_matches(pattern: &str, text: &str) -> bool {
    fn walk(p: &[char], t: &[char]) -> bool {
        match p.first() {
            None => t.is_empty(),
            Some('*') => walk(&p[1..], t) || (!t.is_empty() && walk(p, &t[1..])),
            Some('?') => !t.is_empty() && walk(&p[1..], &t[1..]),
            Some(c) => t.first() == Some(c) && walk(&p[1..], &t[1..]),
        }
    }
    let p: Vec<char> = pattern.to_lowercase().chars().collect();
    let t: Vec<char> = text.to_lowercase().chars().collect();
    walk(&p, &t)
}

pub enum AimTarget {
    /// Along a facade direction.
    Direction([f64; 3]),
    /// At a facade point — each head gets its own direction from its own
    /// position, which is what makes "all of them at the drum riser" one call.
    At([f64; 3]),
}

/// A read of one venue can measure meshes that the shared catalog cannot.
pub(crate) struct Measured {
    catalog: &'static VenueSockets,
    models: BTreeMap<String, luma_scene::aabb::DAabb>,
}

impl Measured {
    pub(crate) async fn load(
        catalog: &'static VenueSockets,
        graph: &VenueGraph,
        files: Option<&VenueFiles>,
        venue_id: &str,
        filter: &Filter,
    ) -> Result<Self> {
        let mut supply = Measured {
            catalog,
            models: BTreeMap::new(),
        };
        if let Some(files) = files {
            let refs: BTreeMap<_, _> = graph
                .nodes()
                .filter(|n| {
                    filter.ids.as_ref().is_none_or(|ids| ids.contains(&n.id))
                        && filter.kind.as_deref().is_none_or(|k| n.kind.as_str() == k)
                        && filter.label.as_deref().is_none_or(|label| {
                            label_matches(label, n.label.as_deref().unwrap_or_default())
                        })
                })
                .filter_map(|node| {
                    let AssetRef::Model(model) = node.asset()? else {
                        return None;
                    };
                    Some((node.catalog_ref.clone()?, model))
                })
                .collect();
            if !refs.is_empty() {
                let wanted = refs.values().map(|m| m.file.clone()).collect();
                let (models, _) = load_models(files, venue_id, wanted).await;
                supply.models = tokio::task::spawn_blocking(move || {
                    refs.into_iter()
                        .filter_map(|(key, model)| {
                            let glb = models.get(&model.file)?.clone();
                            let b = Model::new(model, glb).bounds()?;
                            Some((
                                key,
                                luma_scene::aabb::DAabb::new(b.min.as_dvec3(), b.max.as_dvec3()),
                            ))
                        })
                        .collect()
                })
                .await
                .map_err(|e| StageError::Internal(e.to_string()))?;
            }
        }
        Ok(supply)
    }
}

impl luma_scene::venue::NodeSockets for Measured {
    fn sockets(&self, node: &Node) -> Vec<ResolvedSocket> {
        self.catalog.sockets(node)
    }

    fn bounds(&self, node: &Node) -> Option<luma_scene::aabb::DAabb> {
        self.catalog
            .bounds(node)
            .or_else(|| self.models.get(node.catalog_ref.as_ref()?).copied())
    }
}

pub(crate) fn views(
    graph: &VenueGraph,
    solved: &Solved,
    supply: &impl luma_scene::venue::NodeSockets,
    filter: &Filter,
) -> Vec<NodeView> {
    let scene = build::Scene::new(graph, solved, supply);
    let under = filter.on.as_deref().map(|root| {
        graph
            .subtree(root)
            .into_iter()
            .filter(|id| id != root)
            .collect::<std::collections::BTreeSet<String>>()
    });
    graph
        .nodes()
        .filter(|node| node.kind != NodeKind::Venue)
        .filter_map(|node| {
            let at = scene.footprint(&node.id).or_else(|| {
                // A node with no measurable box still has a place; reporting it
                // with a zero size beats leaving a light out of `nodes()`.
                let corners = audience::Area::of(node).map_or(vec![], |area| area.outline);
                let zero = luma_scene::aabb::DAabb::new(glam::DVec3::ZERO, glam::DVec3::ZERO);
                let bounds = corners.into_iter().fold(zero, |bounds, corner| {
                    let at = build::three_from_facade(corner.extend(0.0));
                    luma_scene::aabb::DAabb::new(bounds.min.min(at), bounds.max.max(at))
                });
                Some(build::Footprint::of(&scene.world(&node.id)?, bounds))
            })?;
            Some(NodeView {
                id: node.id.clone(),
                kind: node.kind.as_str().to_string(),
                catalog_ref: node.catalog_ref.clone(),
                short: node.piece().map(|p| p.short.to_string()),
                label: node.label.clone(),
                host: graph.edge(&node.id).map(|e| e.parent.clone()),
                at,
                origin: build::facade_from_three(scene.world(&node.id)?.w_axis.truncate())
                    .to_array(),
                trim: node.params.get("trim", 0.0),
                face: scene.mounted_face(&node.id),
                tips: scene.tips(&node.id),
                member_count: if node.kind == NodeKind::Array {
                    solved
                        .poses()
                        .filter(|p| {
                            p.parent.as_deref() == Some(&node.id) && p.array_index.is_some()
                        })
                        .count()
                } else {
                    0
                },
            })
        })
        .filter(|view| filter.matches(view, under.as_ref()))
        .collect()
}

/// The same verbs as a real one, over an in-memory graph and no database: a
/// draft is *buildable* rather than *stored*, so previewing a portal costs
/// nothing and stamping it seven times is seven copies of rows the venue's own
/// verbs made. The function stays the source of truth; `Geometry::Assembly` is
/// the static catalog version of a draft.
pub struct Draft {
    graph: VenueGraph,
    solved: luma_scene::venue::ResolvedVenue,
    next: usize,
    /// Rows of lights the draft recorded but did not patch: a fixture is a
    /// patch row and a draft has no patch. Replayed by [`Stage::stamp`] against
    /// the copies, which is the only moment there is a venue to address them in.
    pending: Vec<PendingRow>,
}

pub struct PendingRow {
    pub host: String,
    pub face: [f64; 3],
    pub fixture_path: String,
    pub mode_name: String,
    pub count: usize,
    pub layout: DistributeLayout,
    pub label_prefix: Option<String>,
    /// A draft has no fixtures to aim — its lights are rows on paper until the
    /// stamp — so an aim is recorded against the row and applied to the heads
    /// the stamp lays. Without it a component with pointed heads could not be
    /// authored as a component, which is most of what a component is for.
    pub aim: Option<AimTarget>,
}

/// The id the scratch graph's own root carries. Never persisted — a stamp
/// copies the root's *children*, and the root itself is the draft's floor.
const DRAFT_ROOT: &str = "draft";

impl Draft {
    #[must_use]
    pub fn new(supply: &VenueSockets) -> Draft {
        let graph = VenueGraph::new(Node {
            id: DRAFT_ROOT.to_string(),
            kind: NodeKind::Venue,
            catalog_ref: None,
            label: Some("draft".into()),
            params: Params::default(),
        });
        let solved = luma_scene::venue::resolve(&graph, supply);
        Draft {
            graph,
            solved,
            next: 0,
            pending: Vec::new(),
        }
    }

    pub fn chain(&mut self, supply: &VenueSockets, request: &build::Request) -> Result<Built> {
        let plan = build::compile(
            &build::Scene::new(&self.graph, &self.solved, supply),
            request,
        )
        .map_err(|refusal| StageError::Refused(refusal.to_string()))?;
        self.next += 1;
        let node_id = format!("d{}", self.next);
        plan.apply(&mut self.graph, &node_id, supply)
            .map_err(|error| StageError::Refused(error.to_string()))?;
        self.solved = luma_scene::venue::resolve(&self.graph, supply);
        Ok(Built {
            node_id: node_id.clone(),
            at: plan.at,
            tip: plan.tip_at(&node_id),
            announce: plan.announce.clone(),
            report: PlacementReport::of(&node_id, &self.solved),
        })
    }

    pub fn record(&mut self, row: PendingRow) -> usize {
        self.pending.push(row);
        self.pending.len() - 1
    }

    pub fn aim(&mut self, row: usize, target: AimTarget) -> Result<()> {
        let count = self.pending.len();
        let pending = self.pending.get_mut(row).ok_or_else(|| {
            StageError::NotFound(format!(
                "this draft has {count} rows of lights, so there is no row {row} to aim"
            ))
        })?;
        pending.aim = Some(target);
        Ok(())
    }

    /// Rows of lights recorded against anything that went are dropped with it —
    /// a stamp cannot hang a light on a piece the draft no longer has.
    pub fn remove(&mut self, supply: &VenueSockets, node_id: &str) {
        let gone: std::collections::BTreeSet<String> =
            self.graph.subtree(node_id).into_iter().collect();
        self.graph.remove(node_id);
        self.pending.retain(|row| !gone.contains(&row.host));
        self.solved = luma_scene::venue::resolve(&self.graph, supply);
    }

    pub fn set_params(
        &mut self,
        supply: &VenueSockets,
        node_id: &str,
        params: &BTreeMap<String, f64>,
    ) -> Result<()> {
        let mut params = params.clone();
        if params.contains_key("u") || params.contains_key("v") {
            let (u, v) = surface_offset(
                &self.graph,
                supply,
                node_id,
                params.get("u").copied(),
                params.get("v").copied(),
            )?;
            params.insert("u".into(), u);
            params.insert("v".into(), v);
        }
        let (updated, edge) = parameter_edit(&self.graph, node_id, &params)?;
        match edge {
            Some(edge) => self.graph.insert_placed(updated, edge),
            None => self.graph.insert(updated),
        }
        self.solved = luma_scene::venue::resolve(&self.graph, supply);
        Ok(())
    }

    #[must_use]
    pub fn nodes(&self, supply: &VenueSockets, filter: &Filter) -> Vec<NodeView> {
        views(&self.graph, &self.solved, supply, filter)
    }

    /// The draft's own span, in the facade frame.
    #[must_use]
    pub fn extent(&self, supply: &VenueSockets, filter: &Filter) -> Option<build::Extent> {
        let scene = build::Scene::new(&self.graph, &self.solved, supply);
        scene.extent(
            self.nodes(supply, filter)
                .iter()
                .map(|view| view.id.as_str())
                .collect::<Vec<_>>(),
        )
    }

    pub fn face(&self, supply: &VenueSockets, node_id: &str, face: [f64; 3]) -> Result<String> {
        build::Scene::new(&self.graph, &self.solved, supply)
            .face(node_id, glam::DVec3::from(face))
            .map_err(|refusal| StageError::Refused(refusal.to_string()))
    }

    pub fn surface_point(
        &self,
        supply: &VenueSockets,
        node_id: &str,
        socket: &str,
        point: [f64; 2],
    ) -> Result<(f64, f64)> {
        build::Scene::new(&self.graph, &self.solved, supply)
            .surface_point(node_id, socket, point)
            .map_err(|refusal| StageError::Refused(refusal.to_string()))
    }

    pub fn tip(
        &self,
        supply: &VenueSockets,
        node_id: &str,
        end: Option<[f64; 3]>,
    ) -> Result<build::Tip> {
        build::Scene::new(&self.graph, &self.solved, supply)
            .tip(node_id, end.map(glam::DVec3::from))
            .map_err(|refusal| StageError::Refused(refusal.to_string()))
    }

    #[must_use]
    pub fn summary(&self, supply: &VenueSockets) -> String {
        let mut text = summary(&self.graph, &self.solved, supply);
        let fixtures: usize = self.pending.iter().map(|row| row.count).sum();
        if fixtures > 0 {
            text.push_str(&format!(
                "{fixtures} pending fixtures in {} distributions; patched on stamp.\n",
                self.pending.len()
            ));
        }
        text
    }

    pub fn describe(&self, supply: &VenueSockets) -> String {
        let mut out = describe(
            &self.graph,
            &ResolvedVenue::from(&self.solved),
            &build::Scene::new(&self.graph, &self.solved, supply),
        );
        for row in &self.pending {
            out.push_str(&format!(
                "pending: {} x {} on {} facing ({:.2}, {:.2}, {:.2})\n",
                row.count, row.fixture_path, row.host, row.face[0], row.face[1], row.face[2]
            ));
        }
        out
    }

    #[must_use]
    pub fn solved(&self) -> &luma_scene::venue::ResolvedVenue {
        &self.solved
    }

    #[must_use]
    pub fn resolved(&self) -> ResolvedVenue {
        ResolvedVenue::from(&self.solved)
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.next == 0
    }
}

impl<'a> Stage<'a> {
    /// The whole of the new build surface: a free `place` and a chained `add`
    /// are the same request with and without a tip. What it writes is what
    /// [`luma_scene::build::compile`] planned — the rows, in the order the plan
    /// implies, with a re-rolled joint before the piece that chose its exit.
    pub async fn chain(&self, request: &build::Request) -> Result<Built> {
        let mut access = self.write().await?;
        let supply = venue_graph::sockets(self.resources_root)?;
        let (plan, parent_edge) = {
            let graph = venue_graph::graph(&mut access).await?;
            let solved = venue_graph::resolved(&mut access, self.resources_root).await?;
            let plan = build::compile(&build::Scene::new(&graph, &solved, supply), request)
                .map_err(|refusal| StageError::Refused(refusal.to_string()))?;
            let parent_edge = graph.edge(&plan.parent).cloned();
            (plan, parent_edge)
        };

        // The joint whose exit this piece chose is re-rolled *first*: the child
        // mates the face that roll moved.
        if let (Some(roll), Some(mut edge)) = (plan.parent_roll, parent_edge) {
            if let Some(mate) = edge
                .mate_mut()
                .filter(|mate| (mate.roll - roll).abs() > f64::EPSILON)
            {
                mate.roll = roll;
                venue_graph_db::set_placement(&mut access, &plan.parent, &edge).await?;
            }
        }
        let node_id = self
            .insert(
                &mut access,
                plan.kind.as_str(),
                Some(&plan.catalog_ref),
                plan.label.as_deref(),
                plan.params.clone(),
                plan.edge(),
            )
            .await?;
        if let Some((mine, target_node, target_socket)) = plan.constraint.clone() {
            venue_graph_db::upsert_constraint(
                &mut access,
                &node_id,
                &mine,
                &target_node,
                &target_socket,
            )
            .await?;
        }
        let report = self.report(access, &node_id).await?;
        Ok(Built {
            node_id: node_id.clone(),
            at: plan.at,
            tip: plan.tip_at(&node_id),
            announce: plan.announce.clone(),
            report,
        })
    }

    async fn survey(&self, filter: &Filter) -> Result<(VenueGraph, Solved, Measured)> {
        let mut access = self.read().await?;
        let graph = venue_graph::graph(&mut access).await?;
        drop(access);
        let catalog = venue_graph::sockets(self.resources_root)?;
        let solved = luma_scene::venue::resolve(&graph, catalog);
        let supply = Measured::load(catalog, &graph, self.files, self.venue_id, filter).await?;
        Ok((graph, solved, supply))
    }

    pub async fn nodes(&self, filter: &Filter) -> Result<Vec<NodeView>> {
        let (graph, solved, supply) = self.survey(filter).await?;
        Ok(views(&graph, &solved, &supply, filter))
    }

    /// A conservative clearance check. Deliberate intersections are common
    /// in scenery, so report overlaps without vetoing an import.
    pub(crate) async fn overlapping(&self, id: &str, filter: &Filter) -> Result<Vec<NodeView>> {
        let (graph, solved, supply) = self.survey(&Filter::default()).await?;
        let scene = build::Scene::new(&graph, &solved, &supply);
        if graph.node(id).is_none() {
            return Err(StageError::NotFound(format!("No node {id} in this venue")));
        }
        let target = scene.boxes(id);
        if target.is_empty() || scene.bounds(id).is_none() {
            return Err(StageError::Refused(format!(
                "Cannot measure {id} for collisions"
            )));
        }
        let mut nodes = views(&graph, &solved, &supply, filter);
        nodes.retain(|n| {
            n.id != id
                && scene.boxes(&n.id).iter().any(|(world, bounds)| {
                    target
                        .iter()
                        .any(|(w, b)| luma_scene::aabb::collides(*bounds, world, *b, w))
                })
        });
        Ok(nodes)
    }

    pub async fn extent(&self, filter: &Filter) -> Result<Option<build::Extent>> {
        let (graph, solved, supply) = self.survey(filter).await?;
        let nodes = views(&graph, &solved, &supply, filter);
        Ok(build::Scene::new(&graph, &solved, &supply).extent(nodes.iter().map(|n| n.id.as_str())))
    }

    pub async fn tip(&self, node_id: &str, end: Option<[f64; 3]>) -> Result<build::Tip> {
        let mut access = self.read().await?;
        let graph = venue_graph::graph(&mut access).await?;
        let solved = venue_graph::resolved(&mut access, self.resources_root).await?;
        let supply = venue_graph::sockets(self.resources_root)?;
        build::Scene::new(&graph, &solved, supply)
            .tip(node_id, end.map(glam::DVec3::from))
            .map_err(|refusal| StageError::Refused(refusal.to_string()))
    }

    /// `None` is the venue itself, whose two faces are the floor and the grid.
    pub async fn face_socket(&self, node_id: Option<&str>, face: [f64; 3]) -> Result<String> {
        let mut access = self.read().await?;
        let graph = venue_graph::graph(&mut access).await?;
        let solved = venue_graph::resolved(&mut access, self.resources_root).await?;
        let supply = venue_graph::sockets(self.resources_root)?;
        let node = node_id.map_or_else(|| graph.root().to_string(), str::to_string);
        build::Scene::new(&graph, &solved, supply)
            .face(&node, glam::DVec3::from(face))
            .map_err(|refusal| StageError::Refused(refusal.to_string()))
    }

    pub async fn default_face(&self, node_id: Option<&str>) -> Result<String> {
        let Some(node_id) = node_id else {
            return Ok(luma_scene::venue::FLOOR_SOCKET.to_string());
        };
        let mut access = self.read().await?;
        let graph = venue_graph::graph(&mut access).await?;
        let solved = venue_graph::resolved(&mut access, self.resources_root).await?;
        let supply = venue_graph::sockets(self.resources_root)?;
        build::Scene::new(&graph, &solved, supply)
            .only_face(node_id)
            .map_err(|refusal| StageError::Refused(refusal.to_string()))
    }

    /// Aiming is separate from mounting. A head rests along the normal of the
    /// face it hangs from; this turns it off that normal, and the turn is a
    /// parameter of the fixture, so the stored pose, the beam and the arrows
    /// all move together. The pan/tilt are solved per head from its own mount
    /// frame — `at=` on two flanking wings is two different turns from one
    /// stated intent.
    ///
    /// A light that rides on a part of a fixture is refused, and nothing is
    /// aimed: the solve has not got its mount frame.
    pub async fn aim(&self, nodes: &[String], target: &AimTarget) -> Result<Vec<String>> {
        let mut access = self.write().await?;
        let solved = venue_graph::resolved(&mut access, self.resources_root).await?;
        let mut aimed = Vec::new();
        for id in nodes {
            let Some(pose) = solved.pose(id) else {
                continue;
            };
            if pose.kind != NodeKind::Fixture {
                continue;
            }
            if pose.rides {
                return Err(StageError::Refused(format!(
                    "`{id}` cannot be aimed: it rides on a part of a light that can move \
                     or cannot be found, so where it points from is not known"
                )));
            }
            // The pose already carries the head's current turn, so the mount
            // frame is read back off the *host* rather than off the fixture.
            let (position, basis) = mount_frame(&solved, id);
            let mount = fixture_kinematics::Mount::from_frame(position, basis);
            let direction = match target {
                AimTarget::Direction(d) => data_from_facade(*d),
                AimTarget::At(p) => (data_from_facade(*p) - position).normalize_or_zero(),
            };
            let art = fixture_kinematics::aim_at(&mount, direction);
            let (pan, tilt) = (f64::from(art.pan_rad()), f64::from(art.tilt_rad()));
            venue_graph_db::set_params(
                &mut access,
                id,
                &BTreeMap::from([
                    ("pan".to_string(), Some(pan)),
                    ("tilt".to_string(), Some(tilt)),
                ]),
            )
            .await?;
            aimed.push(id.clone());
        }
        if aimed.is_empty() {
            return Err(StageError::Refused(
                "nothing there is a placed fixture to aim".into(),
            ));
        }
        venue_graph::commit_graph(access).await?;
        Ok(aimed)
    }

    /// `duplicate` pointed at a scratch graph: the copies arrive as ordinary
    /// rows every other verb can edit, and the *function* that drew the draft
    /// stays the source of truth. Each top-level piece takes the stamp's own
    /// plan offset and turn; everything under it is copied unchanged, because
    /// it is already positioned relative to its parent.
    pub async fn stamp(
        &self,
        draft: &Draft,
        at: [f64; 2],
        yaw: f64,
        trim: f64,
    ) -> Result<Vec<String>> {
        let mut access = self.write().await?;
        let root = venue_graph_db::root_id(&mut access)
            .await?
            .ok_or_else(|| StageError::NotFound("this venue has no graph root".into()))?;
        let (sin, cos) = yaw.sin_cos();
        let mut minted: HashMap<String, String> = HashMap::new();
        let mut top = Vec::new();
        for id in draft.graph.subtree(DRAFT_ROOT).into_iter().skip(1) {
            let (Some(node), Some(edge)) = (draft.graph.node(&id), draft.graph.edge(&id)) else {
                continue;
            };
            let on_floor = edge.parent == DRAFT_ROOT;
            let parent = if on_floor {
                root.clone()
            } else {
                match minted.get(&edge.parent) {
                    Some(copy) => copy.clone(),
                    None => continue,
                }
            };
            let mut edge = Edge {
                parent,
                ..edge.clone()
            };
            let mut params: BTreeMap<String, f64> = node
                .params
                .iter()
                .map(|(k, v)| (k.to_string(), v))
                .collect();
            if let Some(mate) = edge.mate_mut().filter(|_| on_floor) {
                mate.roll += yaw;
            }
            if on_floor {
                let (u, v) = (
                    params.get("u").copied().unwrap_or(0.0),
                    params.get("v").copied().unwrap_or(0.0),
                );
                params.insert("u".into(), at[0] + u * cos - v * sin);
                params.insert("v".into(), at[1] + u * sin + v * cos);
                let lift = params.get("trim").copied().unwrap_or(0.0);
                params.insert("trim".into(), lift + trim);
            }
            let copy = self
                .insert(
                    &mut access,
                    node.kind.as_str(),
                    node.catalog_ref.as_deref(),
                    node.label.as_deref(),
                    params,
                    edge,
                )
                .await?;
            if on_floor {
                top.push(copy.clone());
            }
            minted.insert(id, copy);
        }
        venue_graph::commit_graph(access).await?;
        // The lights the draft recorded, laid against the copies. Separate
        // transactions because `distribute` owns its own, and a stamp whose
        // structure landed and whose row did not is visible in `describe()`
        // where a silent rollback would not be.
        for row in &draft.pending {
            let Some(host) = minted.get(&row.host) else {
                continue;
            };
            let socket = self.face_socket(Some(host), row.face).await?;
            let laid = self
                .distribute(
                    Some(host),
                    Some(&socket),
                    &row.fixture_path,
                    &row.mode_name,
                    row.count,
                    row.layout,
                    row.label_prefix.as_deref(),
                )
                .await?;
            // The recorded aim, applied to the heads this stamp laid — each
            // solved from where *this* copy is, so one `at=` in the component
            // converges from every stamp of it rather than from the first.
            if let Some(target) = &row.aim {
                let heads: Vec<String> =
                    laid.report.fixtures.iter().map(|f| f.id.clone()).collect();
                if !heads.is_empty() {
                    self.aim(&heads, target).await?;
                }
            }
        }
        Ok(top)
    }
}

/// Read off the *parent* rather than off the fixture's own pose, because the
/// solve bakes the head's rest aim into that pose ([`luma_scene::venue`]'s
/// `head_turn`) — aiming against it would compound every previous aim.
fn mount_frame(solved: &Solved, id: &str) -> (glam::Vec3, glam::Mat3) {
    let pose = solved.pose(id).expect("caller checked the pose exists");
    let (position, basis) = pose.data_basis();
    let (pan, tilt) = (pose.params.get("pan", 0.0), pose.params.get("tilt", 0.0));
    let turn = fixture_kinematics::articulation_basis_d(pan, tilt);
    (position.as_vec3(), (basis * turn.inverse()).as_mat3())
}

/// Facade is world space (Z-up, house at `+y`) and data space mirrors it in `y`
/// — `luma_scene::coords::world_from_data` is its own inverse.
fn data_from_facade(v: [f64; 3]) -> glam::Vec3 {
    luma_scene::coords::world_from_data(glam::Vec3::new(v[0] as f32, v[1] as f32, v[2] as f32))
}

/// The patch rides along because a host with live output has to republish it
/// and only the caller knows whether it has one — pushing the decision down
/// here would make this module depend on Art-Net to place a light.
pub struct Distributed {
    pub report: DistributeReport,
    pub patch: Vec<crate::models::fixtures::PatchedFixture>,
}

/// Derived from [`luma_scene::catalog`] and the same [`VenueSockets`] the
/// resolver mates against, so a piece's socket list here is the list `attach`
/// will accept — a hand-written table would be a second answer, and the first
/// one an agent believed.
pub fn catalog(resources_root: &Path) -> Result<StageCatalog> {
    let sockets = venue_graph::sockets(resources_root)?;
    Ok(StageCatalog::build(sockets))
}

/// Public because the stage page previews a held copy by inserting exactly this
/// plan into a clone of the graph and resolving it: the ghost and the commit
/// walk one list, so a preview cannot draw a wing the verb would not build.
///
/// `flip` mirrors handedness about the joint. `u` changes sign — it runs along
/// the host feature's tangent, so its sign is which side of that feature a
/// child sits on, and nothing else in the vocabulary is handed (`v` is across,
/// `trim` is up, a span has no side). Every roll negates, and **both** halves of
/// every inner joint take their [`mirror_socket`] name, because a reflection
/// turns the child over as well as the host — mirroring only the host's side
/// built a wing that met its parent on a different socket than the hand-built
/// opposite does.
///
/// A copy lands on a socket, so a node placed by a transform has nothing to
/// land by and is refused. Inside the copy a transform is carried as it is:
/// the parent it is measured from is copied too. It has no mirror, because a
/// mirrored piece is not the same piece turned, so a flip is refused.
pub fn duplicate_plan(
    graph: &VenueGraph,
    node_id: &str,
    parent_id: &str,
    their_socket: &str,
    flip: bool,
) -> Result<Vec<CopyStep>> {
    let mut steps = Vec::new();
    for id in graph.subtree(node_id) {
        // Every node of a subtree hangs on its parent; one that did not would
        // leave its own children nowhere to go, so the plan is refused whole.
        // The venue root has no edge and is not something to copy.
        let (Some(node), Some(edge)) = (graph.node(&id), graph.edge(&id)) else {
            return Err(StageError::NotFound(format!(
                "`{node_id}` is not in this venue"
            )));
        };
        let is_root = id == node_id;
        let mut attachment = edge.attachment.clone();
        match &mut attachment {
            Attachment::Socket(mate) => {
                if flip {
                    mate.my_socket = mirror_socket(&mate.my_socket);
                    mate.their_socket = mirror_socket(&mate.their_socket);
                    mate.roll = -mate.roll;
                }
                // The copy meets its new host by the same socket the original
                // does, so a wing bolted by a truss end is bolted by a truss end.
                if is_root {
                    mate.their_socket = their_socket.to_string();
                }
            }
            Attachment::Free { .. } if is_root => {
                return Err(StageError::Refused(format!(
                    "`{id}` is held by no socket, so a copy of it has none to land by"
                )));
            }
            Attachment::Free { .. } if flip => {
                return Err(StageError::Refused(format!(
                    "`{id}` is held by a transform, which cannot be mirrored"
                )));
            }
            Attachment::Free { .. } => {}
        }
        steps.push(CopyStep {
            source: id.clone(),
            kind: node.kind,
            catalog_ref: node.catalog_ref.clone(),
            label: node.label.clone(),
            parent: if is_root {
                parent_id.to_string()
            } else {
                edge.parent.clone()
            },
            sibling_order: if is_root { None } else { edge.sibling_order },
            attachment,
            params: mirrored(node, flip),
        });
    }
    Ok(steps)
}

pub struct CopyStep {
    /// The node this copies, so the next step can name its copy as a parent.
    pub source: String,
    pub kind: NodeKind,
    pub catalog_ref: Option<String>,
    pub label: Option<String>,
    /// The *source* parent for a descendant; the landing host for the root.
    pub parent: String,
    pub attachment: Attachment,
    pub sibling_order: Option<u32>,
    pub params: BTreeMap<String, f64>,
}

/// A node that has no row yet, for asking the socket supply what it would
/// have. Only ever handed to [`NodeSockets`], which asks a node for its catalog
/// entry and its parameters and never for its identity.
fn probe(kind: &str, catalog_ref: Option<&str>, params: &BTreeMap<String, f64>) -> Node {
    Node {
        id: String::new(),
        kind: NodeKind::from_name(kind).unwrap_or(NodeKind::Piece),
        catalog_ref: catalog_ref.map(str::to_string),
        label: None,
        params: params
            .iter()
            .map(|(k, v)| (k.clone(), *v))
            .collect::<Params>(),
    }
}

/// The two handed parameters: `u` runs along the host feature's tangent, so its
/// sign is which side of that feature a child sits on, and `pan` turns a head
/// about the mount normal, so its sign is which way that head looks. `v` is
/// across, `trim` is up, a span has no side, and a tilt is the same tilt in a
/// mirror.
fn mirrored(node: &Node, flip: bool) -> BTreeMap<String, f64> {
    node.params
        .iter()
        .map(|(key, value)| {
            let value = if flip && matches!(key, "u" | "pan") {
                -value
            } else {
                value
            };
            (key.to_string(), value)
        })
        .collect()
}

/// Candidates must lie ahead of the origin along the normal and within
/// [`RAY_HALF_WIDTH_M`] of the line. The gap is quantized **down** to a
/// buildable span, so the answer is always a length something can actually be
/// made in.
fn cast(
    graph: &VenueGraph,
    solved: &Solved,
    supply: &VenueSockets,
    from_node: &str,
    from_socket: &str,
) -> Option<Reach> {
    let by_node: HashMap<&str, (DMat4, Vec<ResolvedSocket>)> = graph
        .nodes()
        .filter_map(|node| {
            let world = solved.pose(&node.id)?.world;
            Some((node.id.as_str(), (world, supply.sockets(node))))
        })
        .collect();

    let (origin_world, origin_sockets) = by_node.get(from_node)?;
    let socket = origin_sockets.iter().find(|s| s.name == from_socket)?;
    let origin = origin_world.transform_point3(socket.position);
    let direction = origin_world
        .transform_vector3(socket.normal)
        .normalize_or_zero();

    let mut best: Option<Reach> = None;
    for (node, (world, candidates)) in &by_node {
        if *node == from_node {
            continue;
        }
        for candidate in candidates {
            if candidate.socket_type == SocketType::Grab
                || !candidate.socket_type.mates(socket.socket_type)
            {
                continue;
            }
            let at: DVec3 = world.transform_point3(candidate.position);
            let along = (at - origin).dot(direction);
            if along <= LENGTH_STEP_M {
                continue;
            }
            if (at - origin - direction * along).length() > RAY_HALF_WIDTH_M {
                continue;
            }
            let gap_m = quantize_down(along);
            if gap_m < LENGTH_STEP_M {
                continue;
            }
            if best.as_ref().is_none_or(|b| gap_m < b.gap_m) {
                best = Some(Reach {
                    node_id: (*node).to_string(),
                    socket: candidate.name.clone(),
                    gap_m,
                });
            }
        }
    }
    best
}

/// Two indented spaces per level and one node per line, so a diff of two
/// descriptions localises a change to the line it happened on.
///
/// Primarily the *relation* channel — "the mover is on the downstage truss" —
/// but every line also carries the pose the solve gave that relation: `at=` in
/// metres and `heading=` in degrees, both data space, both world. Relations
/// alone cannot be checked. A caller who hangs a row on the face it believes is
/// the underside has no way to find out it was wrong from a tree of parents,
/// and this is the channel it reads after every verb, so the answer to "where
/// did that actually land" has to be on the line rather than one `tiles()`
/// call away.
///
/// Everything the solve left open is appended in the resolver's own words, via
/// the same [`ResolvedVenue`] projection every other surface reads, so a
/// warning reads identically here and on a placement report.
fn describe<S: luma_scene::venue::NodeSockets + ?Sized>(
    graph: &VenueGraph,
    solved: &ResolvedVenue,
    scene: &build::Scene<'_, S>,
) -> String {
    // Which way each light points, as the one stage word `StageDirection`
    // gives it. Only a fixture has a beam to report; a piece's `facing` is the
    // normal its own frame implies and means nothing to a reader.
    // Where each node ended up, for the half of a verb's effect a tree of
    // relations cannot state. Array members are keyed `<id>#<n>` and never
    // match a graph node, so they are simply absent here.
    // Reported in the **facade frame** the build surface states intent in —
    // `+u` stage right, `+v` toward the crowd, `+z` up — not in the data space
    // the rows are stored in. The two mirror in `y`, so a tree that printed the
    // stored triple unlabelled put every upstage piece downstage for a reader
    // checking it against the vocabulary they had just built with.
    //
    // And it is the **footprint centre**, the same number `nodes()` hands back
    // and `place(at=)` takes, not the mesh origin: this is the channel a
    // program verifies itself through, and two answers to "where is it" is
    // exactly the thing that channel exists to rule out.
    let poses: BTreeMap<&str, ([f64; 3], f64)> = solved
        .nodes
        .iter()
        .map(|node| {
            let at = scene.footprint(&node.id).map_or_else(
                || {
                    let origin = luma_scene::coords::world_from_data(glam::Vec3::new(
                        node.position[0] as f32,
                        node.position[1] as f32,
                        node.position[2] as f32,
                    ));
                    [
                        f64::from(origin.x),
                        f64::from(origin.y),
                        f64::from(origin.z),
                    ]
                },
                |print| [print.at[0], print.at[1], print.z],
            );
            (node.id.as_str(), (at, -node.rotation[2]))
        })
        .collect();
    let beams: BTreeMap<&str, &'static str> = solved
        .nodes
        .iter()
        .filter(|node| node.kind == NodeKind::Fixture.as_str())
        .map(|node| {
            (
                node.id.as_str(),
                fixture_kinematics::StageDirection::of(glam::DVec3::from(node.facing).as_vec3())
                    .label(),
            )
        })
        .collect();
    let mut children: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (node, edge) in graph.relations() {
        children
            .entry(edge.parent.as_str())
            .or_default()
            .push(node.id.as_str());
    }

    let root = graph.root();
    let mut out = format!(
        "{root}  venue   at=(u, v, z) metres: +u stage right, +v toward the crowd, +z up\n"
    );
    write_branch(graph, &poses, &beams, &children, root, 1, &mut out);

    out.push('\n');
    out.push_str("dangling:");
    if solved.dangling.is_empty() {
        out.push_str(" none\n");
    } else {
        // One line per *node*, not per socket. A room of a dozen decks has
        // thirty-odd open edges and only ever three or four nodes worth
        // looking at, so a flat list of ids buries the one joint that was
        // meant to be made under the twenty-six that were never going to be.
        // The label is carried because the graph has it and a bare uuid is
        // unreadable.
        out.push('\n');
        let mut by_node: BTreeMap<&str, Vec<&crate::models::venue_graph::ResolvedDangling>> =
            BTreeMap::new();
        for open in &solved.dangling {
            by_node.entry(open.node_id.as_str()).or_default().push(open);
        }
        for (node_id, opens) in by_node {
            let node = graph.node(node_id);
            let kind = node.map_or("?", |n| n.kind.as_str());
            let label = node
                .and_then(|n| n.label.as_deref())
                .map(|l| format!("  \"{l}\""))
                .unwrap_or_default();
            let sockets = opens
                .iter()
                .map(|open| format!("{} ({})", open.socket, open.socket_type))
                .collect::<Vec<_>>()
                .join(", ");
            out.push_str(&format!(
                "  {node_id}  {kind}{label}  {} open: {sockets}\n",
                opens.len()
            ));
        }
    }

    for check in &solved.constraints {
        out.push_str(&format!(
            "constraint: {}.{} -> {}.{}  {}\n",
            check.node_id, check.my_socket, check.target_node, check.target_socket, check.status
        ));
    }
    for warning in &solved.warnings {
        out.push_str(&format!("warning: {warning}\n"));
    }
    out
}

/// Group identical kinds at the same depth/height rather than printing every
/// UUID. Row order is spatial, independent of creation order and random ids.
fn summary(
    graph: &VenueGraph,
    solved: &Solved,
    supply: &impl luma_scene::venue::NodeSockets,
) -> String {
    let nodes = views(graph, solved, supply, &Filter::default());
    let scene = build::Scene::new(graph, solved, supply);
    let mut out = String::from(
        "Stage metres: +u stage right, +v crowd, +z up. at=footprint centre; angles=degrees.\n",
    );
    if let Some(e) = scene.extent(nodes.iter().map(|n| n.id.as_str())) {
        out.push_str(&format!(
            "Bounds min={:.2?} max={:.2?}; centre={:.2?}; size={:.2?}\n",
            e.min, e.max, e.centre, e.size
        ));
    }
    let projected = ResolvedVenue::from(solved);
    out.push_str(&format!(
        "{} placed nodes; {} open sockets.\n",
        nodes.len(),
        projected.dangling.len()
    ));
    // Warnings precede potentially large inventories so they survive output caps.
    for warning in &projected.warnings {
        out.push_str(&format!("warning: {warning}\n"));
    }
    for check in &projected.constraints {
        out.push_str(&format!(
            "constraint: {} -> {}: {}\n",
            check.node_id, check.target_node, check.status
        ));
    }
    let mut rows: BTreeMap<(i64, i64, String), Vec<&NodeView>> = BTreeMap::new();
    for n in &nodes {
        rows.entry((
            (n.at.at[1] * 100.0).round() as i64,
            (n.at.z * 100.0).round() as i64,
            n.kind.clone(),
        ))
        .or_default()
        .push(n);
    }
    let total = rows.len();
    for ((depth, height, kind), members) in rows.iter().take(48) {
        let Some(e) = scene.extent(members.iter().map(|n| n.id.as_str())) else {
            out.push_str(&format!("{} {kind}: no resolved geometry\n", members.len()));
            continue;
        };
        let labels = members
            .iter()
            .filter_map(|n| n.label.as_deref())
            .take(3)
            .collect::<Vec<_>>()
            .join(", ");
        out.push_str(&format!(
            "v={:.2} z={:.2}: {} {kind}; u={:.2}..{:.2}{}\n",
            *depth as f64 / 100.0,
            *height as f64 / 100.0,
            members.len(),
            e.min[0],
            e.max[0],
            if labels.is_empty() {
                String::new()
            } else {
                format!(" ({labels})")
            }
        ));
    }
    if total > 48 {
        out.push_str(&format!(
            "{} more depth/height rows; narrow nodes(kind=, label=, on=, region=).\n",
            total - 48
        ));
    }
    out.push_str("Inspect nodes()/extent() for measurements, groups() for selection names, render() for the scene.\n");
    out
}

fn write_branch(
    graph: &VenueGraph,
    poses: &BTreeMap<&str, ([f64; 3], f64)>,
    beams: &BTreeMap<&str, &'static str>,
    children: &BTreeMap<&str, Vec<&str>>,
    parent: &str,
    depth: usize,
    out: &mut String,
) {
    let Some(ids) = children.get(parent) else {
        return;
    };
    let mut ids = ids.clone();
    ids.sort_unstable();
    for id in ids {
        let Some(node) = graph.node(id) else { continue };
        let indent = "  ".repeat(depth);
        let mut line = format!("{indent}{id}  {}", node.kind.as_str());
        if let Some(catalog_ref) = node.catalog_ref.as_deref() {
            line.push_str(&format!("  {catalog_ref}"));
        }
        if let Some(label) = node.label.as_deref() {
            line.push_str(&format!("  \"{label}\""));
        }
        if let Some(edge) = graph.edge(id) {
            match edge.mate() {
                Some(mate) => {
                    line.push_str(&format!(
                        "  by {} on .{}",
                        mate.my_socket, mate.their_socket
                    ));
                    if mate.roll.abs() > f64::EPSILON {
                        line.push_str(&format!("  yaw={:.0}deg", mate.roll.to_degrees()));
                    }
                }
                None => line.push_str("  by a transform"),
            }
        }
        let area = audience::Area::of(node);
        if let Some(area) = &area {
            line.push_str(&format!(
                "  {} corners round {:.0} m2  density={:.2}",
                area.outline.len(),
                audience::size_m2(&area.outline),
                area.density
            ));
            if let Some(dress) = area.dress {
                line.push_str(&format!("  dress={}", dress.label().to_lowercase()));
            }
            if let Some(phones) = area.phones {
                line.push_str(&format!("  phones={phones:.2}"));
            }
        }
        for (key, value) in node.params.iter().filter(|_| area.is_none()) {
            // Angles are radians in the graph and degrees at every surface —
            // this is one of those surfaces. See `venue::ANGLE_PARAMS`.
            if luma_scene::venue::ANGLE_PARAMS.contains(&key) {
                line.push_str(&format!("  {key}={:.0}deg", value.to_degrees()));
            } else {
                line.push_str(&format!("  {key}={value:.2}"));
            }
        }
        // Which way it points, for the half of a patch a tree of relations
        // cannot otherwise say. A face is only "underneath" for a piece the
        // right way up, and nothing else here would ever tell a reader that
        // the row it just hung is looking at the roof.
        if let Some(([u, v, z], heading)) = poses.get(id) {
            line.push_str(&format!(
                "  at=({u:.2}, {v:.2}, {z:.2})  heading={:.0}deg",
                heading.to_degrees()
            ));
        }
        if let Some(word) = beams.get(id) {
            line.push_str(&format!("  beam={word}"));
        }
        out.push_str(&line);
        out.push('\n');
        write_branch(graph, poses, beams, children, id, depth + 1, out);
    }
}

fn require_kind(kind: &str) -> Result<()> {
    match NodeKind::from_name(kind) {
        Some(NodeKind::Venue) => Err(StageError::Refused(
            "a venue has exactly one root, and it is made with the venue".into(),
        )),
        Some(NodeKind::Layer | NodeKind::Group) => Err(StageError::Refused(
            "a layer or group has no sockets".into(),
        )),
        // A light is two rows, its node and its patch row, and only
        // `distribute` (or a duplicate of a light) writes both.
        Some(NodeKind::Fixture) => Err(StageError::Refused(
            "a light is added with `distribute`, which patches it as it places it".into(),
        )),
        Some(_) => Ok(()),
        None => Err(StageError::Refused(format!("`{kind}` is not a node kind"))),
    }
}

/// Every id a caller names must belong to the venue it was admitted to. Node
/// ids are *not* authorization.
async fn require_in_venue(access: &mut VenueAccess<'_, Write>, ids: &[&str]) -> Result<()> {
    let owned: Vec<String> = ids.iter().map(|id| (*id).to_string()).collect();
    let found = venue_graph_db::nodes_in_venue(access, &owned).await?;
    if found.len() == owned.len() {
        return Ok(());
    }
    // A refusal, not a not-found: which venue a node is in is this call's
    // precondition, and naming another room's node is the caller violating it.
    Err(StageError::Refused("that node is not in this venue".into()))
}

/// The path is
/// joined onto a root directory, so it is constrained where it is joined rather
/// than trusted where it came from.
fn confine(path: &str) -> Result<&str> {
    let escapes = Path::new(path).components().any(|component| {
        matches!(
            component,
            std::path::Component::ParentDir
                | std::path::Component::RootDir
                | std::path::Component::Prefix(_)
        )
    });
    if escapes {
        return Err(StageError::Refused(format!(
            "fixture path escapes the fixture library: {path}"
        )));
    }
    Ok(path)
}

/// Every key present, every value kept. The `Option` in the DB layer is for
/// clearing a key, which the wire has no spelling for yet.
fn keep(params: BTreeMap<String, f64>) -> BTreeMap<String, Option<f64>> {
    params.into_iter().map(|(k, v)| (k, Some(v))).collect()
}

/// The host-surface `(u, v)` parameters that centre `node_id` at `(u, v)`
/// facade metres from its host's footprint centre — what `place`'s `at=`
/// means — so a nudge reads in the frame the piece was placed in rather than
/// in the host's own surface axes, which on a deck run the other way. `None`
/// keeps the node where it stands on that axis.
///
/// The surface parameters move the footprint rigidly in the host's plane, so
/// three solves (where it is, and one step along each parameter) give the
/// map exactly.
fn surface_offset(
    graph: &VenueGraph,
    supply: &VenueSockets,
    node_id: &str,
    u: Option<f64>,
    v: Option<f64>,
) -> Result<(f64, f64)> {
    let parent = graph
        .edge(node_id)
        .map(|edge| edge.parent.clone())
        .ok_or_else(|| StageError::Refused(format!("`{node_id}` is not placed on anything")))?;
    let node = graph
        .node(node_id)
        .cloned()
        .ok_or_else(|| StageError::NotFound(format!("node `{node_id}` does not exist")))?;
    let centre = |graph: &VenueGraph, id: &str| {
        let solved = luma_scene::venue::resolve(graph, supply);
        let filter = Filter {
            ids: Some(vec![id.to_string()]),
            ..Filter::default()
        };
        views(graph, &solved, supply, &filter)
            .into_iter()
            .find(|view| view.id == id)
            .map(|view| view.at.at)
    };
    let (u0, v0) = (node.params.get("u", 0.0), node.params.get("v", 0.0));
    let at = |du: f64, dv: f64| {
        let mut moved = graph.clone();
        let mut node = node.clone();
        node.params.set("u".to_string(), u0 + du);
        node.params.set("v".to_string(), v0 + dv);
        moved.insert(node);
        centre(&moved, node_id)
            .ok_or_else(|| StageError::Refused(format!("`{node_id}` does not solve on its host")))
    };
    let here = at(0.0, 0.0)?;
    let along_u = at(1.0, 0.0)?;
    let along_v = at(0.0, 1.0)?;
    let mark = centre(graph, &parent).unwrap_or([0.0, 0.0]);
    let target = [
        u.map_or(here[0], |u| mark[0] + u),
        v.map_or(here[1], |v| mark[1] + v),
    ];
    let (a, b) = (
        [along_u[0] - here[0], along_u[1] - here[1]],
        [along_v[0] - here[0], along_v[1] - here[1]],
    );
    let want = [target[0] - here[0], target[1] - here[1]];
    let det = a[0] * b[1] - a[1] * b[0];
    if det.abs() > 1e-9 {
        let du = (want[0] * b[1] - want[1] * b[0]) / det;
        let dv = (a[0] * want[1] - a[1] * want[0]) / det;
        return Ok((u0 + du, v0 + dv));
    }
    // A host that slides one way only (a truss): the nearest the node can get.
    let nearest = |axis: [f64; 2]| {
        let length = axis[0] * axis[0] + axis[1] * axis[1];
        (length > 1e-12).then(|| (want[0] * axis[0] + want[1] * axis[1]) / length)
    };
    match (nearest(a), nearest(b)) {
        (Some(du), _) => Ok((u0 + du, v0)),
        (None, Some(dv)) => Ok((u0, v0 + dv)),
        (None, None) => Err(StageError::Refused(format!(
            "`{node_id}` cannot slide on what it is mounted to; turn it with `yaw` or place it again"
        ))),
    }
}

fn parameter_edit(
    graph: &VenueGraph,
    node_id: &str,
    params: &BTreeMap<String, f64>,
) -> Result<(Node, Option<Edge>)> {
    let mut node = graph
        .node(node_id)
        .cloned()
        .ok_or_else(|| StageError::NotFound(format!("node `{node_id}` does not exist")))?;
    let mut edge = graph.edge(node_id).cloned();
    let names = node.parameter_names(edge.as_ref());
    for (key, value) in params {
        if !names.contains(&key.as_str()) {
            return Err(StageError::Refused(format!(
                "unsupported parameter `{key}` for {} `{node_id}`; available: {}",
                node.catalog_ref.as_deref().unwrap_or(node.kind.as_str()),
                names.join(", ")
            )));
        }
        if !value.is_finite() {
            return Err(StageError::Refused(format!(
                "parameter `{key}` must be finite"
            )));
        }
        if key == "yaw" {
            edge.as_mut()
                .and_then(Edge::mate_mut)
                .expect("only a mated node takes a yaw")
                .roll = *value;
        } else {
            node.params.set(key.clone(), *value);
        }
    }
    Ok((node, edge))
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_bare_label_finds_what_it_begins() {
        for label in ["Totem L", "totem_r", "Totem", "totem 2", "TOTEM-3"] {
            assert!(super::label_matches("Totem", label), "{label}");
        }
        for label in ["Totems", "Totemic", "Front Totem"] {
            assert!(!super::label_matches("Totem", label), "{label}");
        }
        assert!(super::label_matches("tot*", "Totems"));
    }
    use super::{mirror_socket, quantize, quantize_down};

    #[test]
    fn lengths_are_quantized_to_the_half_metre() {
        assert!((quantize(3.2) - 3.0).abs() < 1e-9);
        assert!((quantize(3.3) - 3.5).abs() < 1e-9);
        assert!((quantize_down(3.4) - 3.0).abs() < 1e-9);
        // Never zero: a run of no length is not a run.
        assert!((quantize(0.1) - 0.5).abs() < 1e-9);
    }

    #[test]
    fn a_side_is_swapped_and_a_sideless_socket_is_its_own_mirror() {
        assert_eq!(mirror_socket("corner_fl"), "corner_fr");
        assert_eq!(mirror_socket("corner_fr"), "corner_fl");
        assert_eq!(mirror_socket("edge_left"), "edge_right");
        assert_eq!(mirror_socket("face_-z"), "face_+z");
        assert_eq!(mirror_socket("end_a"), "end_a");
        assert_eq!(mirror_socket("top"), "top");
        for name in ["corner_bl", "edge_right", "face_+z", "seat"] {
            assert_eq!(mirror_socket(&mirror_socket(name)), name);
        }
    }
}
