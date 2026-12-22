//! A venue as a new MVR scene: what stands in the room where the solved venue
//! has it, with its patch. It places things so that [`super::mvr_venue`] puts
//! them back where they were, and it is the same for a venue that came from an
//! MVR as for one that did not.
//!
//! Something held by its transform is written under what it is held to, which
//! keeps the tree of an imported scene. What hangs from a part of a fixture is
//! written as just where it is on that part, whatever the fixture's rest aim.
//! Something mated to a socket is written beside its host: the mate is Luma's,
//! and some readers ignore the matrix of a parent when they place a fixture.
//! Anything outside a layer goes into a layer named after the venue.
//!
//! Written: fixtures imported from GDTF, with the file's own bytes; pieces
//! that are one GLB, which is a venue file or a catalog mesh;
//! generated truss, as a GLB of the mesh the stage draws; and pieces with no
//! shape, as groups. A piece with a role goes by it, drawn or not, and a
//! fixture names the focus point it is aimed at. A repeated venue model is written once
//! as a symbol with a placement per use. Anything else in the room is
//! [`Omitted`], and a file without it is made only for a caller that asks for
//! one.
//!
//! The scene holds placements and patch, so what Luma keeps beside those is
//! not listed: selection groups, the room and its surroundings, and Luma's own
//! materials on catalog meshes. A fixture's rest aim is part of its pose.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use glam::{DAffine3, DMat3, DMat4, DVec3};
use luma_mvr::{
    Address, Content, Fixture, Geometry, Layer, Matrix, Mvr, SceneNode, Source, Symdef,
};
use luma_render::materials::ALUMINIUM;
use luma_scene::asset::{AssetRef, Placement};
use luma_scene::catalog::{self, node_params};
use luma_scene::mesh::export::glb;
use luma_scene::venue::{Attachment, Edge, NodeKind, NodePose, Params, Warning};
use sqlx::SqlitePool;

use crate::database::local::venue_access::{Read, VenueAccess, VenueResource};
use crate::database::local::{
    fixtures as fixtures_db, venue_graph as venue_graph_db, venues as venues_db,
};
use crate::fixtures::imported::{self, Modes};
use crate::models::fixtures::PatchedFixture;
use crate::models::venue_graph::NodeRole;
use crate::mvr_import::{models::MVR_FROM_MODEL, stage_from_mvr, HALF_TURN};
use crate::services::mvr_venue::across;
use crate::sync::venue_files::{FileHash, VenueFiles};
use crate::venue_graph;

#[derive(Debug)]
pub struct Export {
    pub mvr: Mvr,
    /// Empty unless the caller allowed omissions.
    pub omitted: Vec<Omitted>,
}

/// Something in the venue that the file does not have.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Omitted {
    /// The venue node's id, or a derived array member's.
    pub node: String,
    pub name: String,
    pub why: Why,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Why {
    /// A library or built-in fixture: there is no GDTF to describe it.
    NoGdtf,
    /// Its console number comes from a fixture missing from the export.
    MissingMultipatch,
    /// It goes with a part of a fixture, which in an MVR only a fixture or a
    /// truss can: it is written where that part rests and does not follow.
    OnGeometry,
    /// It is an assembly of models, or a catalog ref this build does not know.
    NoModel,
    /// The solved venue gives it no place.
    NotInRoom,
    /// Its file or its patch cannot be read.
    Unreadable(String),
}

#[derive(Debug, thiserror::Error)]
pub enum ExportError {
    #[error("{} items in this venue cannot be written to an MVR", .0.len())]
    Omits(Vec<Omitted>),
    #[error("{0}")]
    Failed(String),
}

impl From<String> for ExportError {
    fn from(error: String) -> Self {
        Self::Failed(error)
    }
}

/// The venue as an MVR. The same venue gives the same bytes. Files this device
/// lacks are downloaded.
///
/// # Errors
/// [`ExportError::Omits`] when something cannot be written and
/// `allow_omissions` is false; otherwise the venue cannot be read or the
/// archive is past what a reader takes.
pub async fn export(
    pool: &SqlitePool,
    files: &VenueFiles,
    resources_root: &Path,
    venue_id: &str,
    allow_omissions: bool,
) -> Result<Export, ExportError> {
    let open = || async {
        VenueAccess::<Read>::read(pool, VenueResource::Venue(venue_id))
            .await
            .map_err(|error| error.to_string())
    };
    let mut assets = Assets {
        files,
        venue_id,
        meshes: crate::resources::meshes_root(Some(resources_root)),
        archive: BTreeMap::new(),
        named: HashMap::new(),
        modes: HashMap::new(),
        drawn: HashMap::new(),
        symdefs: BTreeMap::new(),
    };

    // A fixture's GDTF says how far below its clamp it hangs, so the files come
    // before the solve. One that does not come is not asked for again: it would
    // arrive after the fixture was placed without it.
    let patch = fixtures_db::get_patched_fixtures(&mut open().await?).await?;
    for named in patch
        .iter()
        .filter_map(|row| imported::parse(&row.fixture_path))
    {
        if !assets.modes.contains_key(&named.hash) {
            let modes = assets.gdtf(&named.hash).await;
            assets.modes.insert(named.hash, modes);
        }
    }

    let mut access = open().await?;
    let venue = venues_db::get_venue(&mut access).await?;
    let solved = venue_graph::resolved(&mut access, resources_root).await?;
    let rows = venue_graph_db::get_graph(&mut access).await?;
    let patch = fixtures_db::get_patched_fixtures(&mut access).await?;
    drop(access);
    for pose in solved.poses() {
        if let Some(AssetRef::Model(model)) = pose.asset() {
            *assets.drawn.entry(model.file).or_default() += 1;
        }
    }

    let mut written: Vec<Written> = Vec::new();
    let mut omitted = Vec::new();
    let mut omit = |node: &str, name: String, why| {
        omitted.push(Omitted {
            node: node.to_owned(),
            name,
            why,
        });
    };

    // The query orders by persistent id. Repatching or moving a light must
    // never renumber it or its neighbours. Reserve the numeric part as well
    // for consoles that read only FixtureIDNumeric.
    let reserved: HashSet<_> = patch
        .iter()
        .filter_map(|row| row.fixture_number.as_deref())
        .map(Fixture::numeric_id)
        .collect();
    let mut free_numbers = (1..).filter(|n| !reserved.contains(n));
    let lights: HashMap<_, _> = patch
        .iter()
        .map(|row| {
            let number = row.fixture_number.clone().unwrap_or_else(|| {
                free_numbers
                    .next()
                    .expect("one number per fixture")
                    .to_string()
            });
            (row.id.as_str(), (number, row))
        })
        .collect();
    for row in &patch {
        if solved.pose(&row.id).is_none() {
            let name = row.label.clone().unwrap_or_else(|| row.model.clone());
            omit(&row.id, name, Why::NotInRoom);
        }
    }
    let edges: HashMap<&str, &Edge> = rows
        .nodes
        .iter()
        .filter_map(|node| Some((node.id.as_str(), node.placement.as_ref()?)))
        .collect();

    let roles: HashMap<&str, NodeRole> = rows
        .nodes
        .iter()
        .filter_map(|node| Some((node.id.as_str(), node.role?)))
        .collect();

    // Each pose so far, as where what is beside it is written and where what
    // is held to it is. Neither for the room's own.
    let mut within: HashMap<&str, (Option<Place>, Option<Place>)> = HashMap::new();
    for pose in solved.poses() {
        let array = pose.array_index.and(pose.node.rsplit_once('#'));
        let host = array.map_or(pose.parent.as_deref(), |(array, _)| Some(array));
        let (beside, held) = host
            .and_then(|host| within.get(host))
            .cloned()
            .unwrap_or_default();
        let edge = edges.get(pose.node.as_str());
        let place = match edge.map(|edge| (&edge.parent, &edge.attachment)) {
            Some((parent, Attachment::Free { at, geometry })) => held.map(|held| Place {
                // Only the fixture itself has the geometry, not what it is in
                // when it is omitted.
                on: geometry
                    .as_ref()
                    .filter(|_| written[held.item].uuid == across(venue_id, parent))
                    .map(|link| {
                        let from = pose.mount() * at.matrix().inverse();
                        (link.clone(), frame(from, HALF_TURN, DVec3::ZERO))
                    })
                    .or(held.on),
                item: held.item,
            }),
            _ => beside,
        };
        let light = lights.get(pose.node.as_str());
        let role = roles.get(pose.node.as_str());
        let catalog_ref = pose.catalog_ref.as_deref().unwrap_or_default();
        let (name, made) = if let Some((number, row)) = light {
            (row.label.clone(), assets.fixture(row, number, pose).await)
        } else if pose.is_set_piece() || role.is_some() {
            let name = pose.label.clone();
            let name = name.or_else(|| Some(pose.asset()?.piece()?.display_name.to_owned()));
            let files = match pose.catalog_ref {
                None => Ok(vec![]),
                Some(_) => assets
                    .model(pose.asset(), &pose.params)
                    .await
                    .map(|file| vec![file]),
            };
            let content = match role {
                None => Content::SceneObject,
                Some(NodeRole::Truss) => Content::Truss,
                Some(NodeRole::VideoScreen) => Content::VideoScreen,
                Some(NodeRole::FocusPoint) => Content::FocusPoint,
            };
            (name, files.map(|files| (content(files), DVec3::ZERO)))
        } else if is_group(pose) {
            (pose.label.clone(), Ok((Content::Group, DVec3::ZERO)))
        } else {
            within.insert(&pose.node, (place.clone(), place));
            continue;
        };
        let item = match made {
            Ok((content, origin)) => {
                let world = match content {
                    // A group has no body to turn.
                    Content::Group => frame(pose.world, DMat3::IDENTITY, origin),
                    _ => frame(pose.world, HALF_TURN, origin),
                };
                let name = name.unwrap_or_default();
                let mut place = place.clone();
                let linked = matches!(content, Content::Fixture(_) | Content::Truss(_));
                let on = place.as_mut().filter(|_| !linked);
                if on.and_then(|place| place.on.take()).is_some() {
                    omit(&pose.node, name.clone(), Why::OnGeometry);
                }
                written.push(Written {
                    is_layer: pose.kind == NodeKind::Layer,
                    uuid: across(venue_id, &pose.node),
                    name,
                    world,
                    content,
                    place,
                });
                let item = written.len() - 1;
                Some(Place { item, on: None })
            }
            Err(why) => {
                let fallback = light.map_or(catalog_ref, |(_, row)| &row.model);
                omit(&pose.node, name.unwrap_or_else(|| fallback.to_owned()), why);
                None
            }
        };
        // MVR has nothing under a focus point, so that goes beside it.
        let inside = item.filter(|_| role != Some(&NodeRole::FocusPoint));
        within.insert(&pose.node, (place.clone(), inside.or(place)));
    }

    // A multipatch can only name a numbered fixture actually in this file.
    // Keep a fallback number for an orphan if the caller accepts omissions.
    let numbered: HashSet<_> = written
        .iter()
        .filter_map(|item| match &item.content {
            Content::Fixture(f) if f.multipatch.is_none() => Some(item.uuid.clone()),
            _ => None,
        })
        .collect();
    for item in &mut written {
        if let Content::Fixture(light) = &mut item.content {
            if let Some(parent) = &light.multipatch {
                if numbered.contains(parent) {
                    light.fixture_id.clear();
                } else {
                    omit(
                        &across(venue_id, &item.uuid),
                        item.name.clone(),
                        Why::MissingMultipatch,
                    );
                    light.multipatch = None;
                }
            }
        }
    }

    // Rows the solve could not place have no pose to be found by above.
    let patched: HashSet<&str> = patch.iter().map(|row| row.id.as_str()).collect();
    for warned in solved.warnings() {
        if matches!(
            warned.warning,
            Warning::Unreachable | Warning::UnknownKind(_)
        ) && !patched.contains(warned.node.as_str())
        {
            omit(&warned.node, warned.node.clone(), Why::NotInRoom);
        }
    }

    if !allow_omissions && !omitted.is_empty() {
        return Err(ExportError::Omits(omitted));
    }
    // A point that is not written is in `omitted`; its lights name none.
    let points: HashSet<String> = written
        .iter()
        .filter(|item| matches!(item.content, Content::FocusPoint(_)))
        .map(|item| item.uuid.clone())
        .collect();
    let aims: HashMap<String, String> = rows
        .nodes
        .iter()
        .filter_map(|node| {
            Some((
                across(venue_id, &node.id),
                across(venue_id, node.focus.as_ref()?),
            ))
        })
        .collect();
    for item in &mut written {
        if let Content::Fixture(fixture) = &mut item.content {
            let point = aims.get(&item.uuid).filter(|point| points.contains(*point));
            fixture.focus = point.cloned();
        }
    }
    let layers = layers(written, venue_id, venue.name);
    let archive = assets.archive;
    let symdefs: Vec<_> = assets.symdefs.into_values().collect();
    let mvr = tokio::task::spawn_blocking(move || Mvr::new(&layers, &symdefs, &archive))
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| error.to_string())?;
    Ok(Export { mvr, omitted })
}

/// The files of the archive being made.
struct Assets<'a> {
    files: &'a VenueFiles,
    venue_id: &'a str,
    meshes: PathBuf,
    archive: BTreeMap<String, Vec<u8>>,
    /// What each file is called in the archive, by what it is.
    named: HashMap<String, String>,
    /// Each GDTF of the venue, read once.
    modes: HashMap<FileHash, Result<Modes, String>>,
    /// How many poses draw each of the venue's models.
    drawn: HashMap<FileHash, usize>,
    /// Those that more than one does, once they are in the archive.
    symdefs: BTreeMap<FileHash, Symdef>,
}

impl Assets<'_> {
    /// The fixture, and where in its housing's frame MVR places it by.
    async fn fixture(
        &mut self,
        row: &PatchedFixture,
        number: &str,
        pose: &NodePose,
    ) -> Result<(Content, DVec3), Why> {
        let named = imported::parse(&row.fixture_path).ok_or(Why::NoGdtf)?;
        let modes = self
            .modes
            .get(&named.hash)
            .ok_or_else(|| Why::Unreadable("it was patched during the export".into()))?
            .as_ref()
            .map_err(|why| Why::Unreadable(why.clone()))?;
        // An unresolved housing stands at its mount, with the scene's own
        // model if it has one. Its file and mode still belong to the light.
        if named.mode.trim().is_empty() {
            return Err(Why::Unreadable("the fixture has no mode".into()));
        }
        let base_plate = if pose.is_drawn_as_piece() {
            DVec3::ZERO
        } else {
            let definition = modes
                .get(named.mode)
                .ok_or_else(|| Why::Unreadable("the file has no such mode".into()))?
                .as_ref()
                .map_err(|why| Why::Unreadable(why.clone()))?;
            definition
                .library
                .as_ref()
                .and_then(|library| library.import.as_ref())
                .map_or(DVec3::ZERO, |import| import.drawn.base_plate.as_dvec3())
        };
        let addresses = row
            .patch
            .blocks()
            .iter()
            .map(|(dmx_break, at)| {
                // MVR counts channels from the first of universe 1.
                let before = u32::from(at.universe()).checked_sub(1);
                let before =
                    before.ok_or_else(|| Why::Unreadable("an MVR has no DMX universe 0".into()))?;
                Ok(Address {
                    dmx_break: *dmx_break,
                    absolute: before * 512 + u32::from(at.address()),
                })
            })
            .collect::<Result<_, _>>()?;
        let geometry = if let Some(asset) = pose.asset() {
            Some(self.model(Some(asset), &pose.params).await?)
        } else {
            None
        };
        let gdtf = self.named.get(named.hash.as_str()).ok_or(Why::NoGdtf)?;
        Ok((
            Content::Fixture(Fixture {
                gdtf: gdtf.clone(),
                geometry,
                mode: named.mode.to_owned(),
                fixture_id: number.to_string(),
                // Set once it is known what is written.
                focus: None,
                multipatch: row
                    .multipatch_of
                    .as_ref()
                    .map(|of| across(self.venue_id, of)),
                addresses,
                invert_pan: row.invert_pan,
                invert_tilt: row.invert_tilt,
            }),
            base_plate,
        ))
    }

    /// Puts the venue's GDTF in the archive, and reads its modes.
    async fn gdtf(&mut self, hash: &FileHash) -> Result<Modes, String> {
        let (name, path) = self.venue_file(hash).await?;
        let bytes = read(path).await?;
        let modes = imported::modes_of(crate::fixtures::gdtf::File::read_breaks(&bytes)?, hash);
        self.put(hash.as_str(), &name, "gdtf", bytes);
        Ok(modes)
    }

    /// What an object that draws an asset is made of.
    async fn model(&mut self, asset: Option<AssetRef>, params: &Params) -> Result<Geometry, Why> {
        let piece = match asset.ok_or(Why::NoModel)? {
            AssetRef::Model(model) => {
                let source = self.own_model(&model.file).await.map_err(Why::Unreadable)?;
                let matrix = placed(model.placement);
                return Ok(Geometry { source, matrix });
            }
            AssetRef::Catalog(piece) => piece,
            AssetRef::Audience => return Err(Why::NoModel),
        };
        let name = self.catalog_model(piece, params).await?;
        Ok(whole(name))
    }

    /// One of the venue's models: its file, or the symbol of it.
    async fn own_model(&mut self, hash: &FileHash) -> Result<Source, String> {
        let name = match self.named.get(hash.as_str()) {
            Some(name) => name.clone(),
            None => {
                let (name, path) = self.venue_file(hash).await?;
                let bytes = read(path).await?;
                self.put(hash.as_str(), &name, "glb", bytes)
            }
        };
        if self.drawn.get(hash).is_none_or(|&times| times < 2) {
            return Ok(Source::File(name));
        }
        let venue_id = self.venue_id;
        let symdef = self.symdefs.entry(hash.clone()).or_insert_with(|| Symdef {
            uuid: across(venue_id, hash.as_str()),
            name: name.strip_suffix(".glb").unwrap_or(&name).to_owned(),
            geometry: vec![whole(name)],
        });
        Ok(Source::Symbol(symdef.uuid.clone()))
    }

    /// The archive's name for the one GLB a catalog piece is.
    async fn catalog_model(
        &mut self,
        piece: &catalog::Piece,
        params: &Params,
    ) -> Result<String, Why> {
        match piece.geometry {
            catalog::Geometry::Mesh { path } => {
                if let Some(name) = self.named.get(path) {
                    return Ok(name.clone());
                }
                let bytes = read(self.meshes.join(path))
                    .await
                    .map_err(Why::Unreadable)?;
                Ok(self.put(path, path, "glb", bytes))
            }
            catalog::Geometry::Procedural(family) => {
                let part = node_params(family, params);
                // Pieces built alike share the key, and so the file.
                let key = part.mesh_key();
                if let Some(name) = self.named.get(&key) {
                    return Ok(name.clone());
                }
                let bytes = glb(&part.mesh(), &ALUMINIUM);
                Ok(self.put(&key, &key.replace('/', "_"), "glb", bytes))
            }
            _ => Err(Why::NoModel),
        }
    }

    /// Puts the file `key` in the archive, called what it was called or as near
    /// as an archive allows. Returns that.
    fn put(&mut self, key: &str, called: &str, kind: &str, bytes: Vec<u8>) -> String {
        let called = called.rsplit('/').next().unwrap_or(called);
        let stem = match called.rsplit_once('.') {
            Some((stem, end)) if end.eq_ignore_ascii_case(kind) => stem,
            _ => called,
        };
        // What FAT32 and NTFS can hold, short enough for a number and an end.
        let stem: String = stem
            .chars()
            .map(|c| match c {
                c if c.is_control() || "<>:\"/\\|?*".contains(c) => '_',
                c => c,
            })
            .scan(0, |length, c| {
                *length += c.len_utf8();
                (*length <= 200).then_some(c)
            })
            .collect();
        let stem = match stem.trim() {
            "" => "file",
            stem => stem,
        };
        let taken = |name: &str| {
            let name = name.to_lowercase();
            self.archive.keys().any(|held| held.to_lowercase() == name)
        };
        let name = std::iter::once(format!("{stem}.{kind}"))
            .chain((2..).map(|n| format!("{stem} {n}.{kind}")))
            .find(|name| !taken(name))
            .expect("there is always another number");
        self.archive.insert(name.clone(), bytes);
        self.named.insert(key.to_owned(), name.clone());
        name
    }

    /// What the venue's file is called, and where it is on this device.
    async fn venue_file(&self, hash: &FileHash) -> Result<(String, PathBuf), String> {
        let file = self.files.resolve(self.venue_id, hash).await;
        let name = file.map_err(|error| error.to_string())?.name;
        let path = self.files.fetch(self.venue_id, hash).await;
        Ok((name, path.map_err(|error| error.to_string())?))
    }
}

/// Where something is written.
#[derive(Clone)]
struct Place {
    /// What it is in, of what is [`Written`] already.
    item: usize,
    /// The geometry of that fixture it is on, and where that is in the file's
    /// world while the motors are home.
    on: Option<(String, DAffine3)>,
}

/// Something the file will have, before it is known what is in it.
struct Written {
    is_layer: bool,
    uuid: String,
    name: String,
    /// Where it stands in the file's world.
    world: DAffine3,
    content: Content,
    /// None for what is in a layer of the venue's own.
    place: Option<Place>,
}

/// Only explicit layers become layers. A loose group stays a group.
fn layers(written: Vec<Written>, venue_id: &str, venue: String) -> Vec<Layer> {
    let worlds: Vec<DAffine3> = written.iter().map(|item| item.world).collect();
    let mut children: Vec<Vec<SceneNode>> = written.iter().map(|_| Vec::new()).collect();
    let mut layers = Vec::new();
    let mut loose = Vec::new();
    // Last first, so that each has all its children by the time it is put in
    // its parent.
    for (index, item) in written.into_iter().enumerate().rev() {
        let mut inside = std::mem::take(&mut children[index]);
        inside.reverse();
        let parent = item.place.as_ref().map(|place| place.item);
        let on = item.place.and_then(|place| place.on);
        let (child_position, on) = on.unzip();
        let from = on.or_else(|| Some(worlds[parent?]));
        let matrix = matrix(from.map_or(item.world, |from| from.inverse() * item.world));
        let node = match (item.is_layer, item.content) {
            (true, Content::Group) => {
                layers.push(Layer {
                    uuid: item.uuid,
                    name: item.name,
                    matrix,
                    children: inside,
                });
                continue;
            }
            (_, content) => SceneNode {
                uuid: item.uuid,
                name: item.name,
                matrix,
                child_position,
                content,
                children: inside,
            },
        };
        match parent {
            Some(parent) => children[parent].push(node),
            None => loose.push(node),
        }
    }
    layers.reverse();
    if layers.is_empty() || !loose.is_empty() {
        loose.reverse();
        layers.push(Layer {
            // A sample library can use a readable key such as "venue-main".
            uuid: uuid::Uuid::try_parse(venue_id)
                .ok()
                .filter(|id| !id.is_nil())
                .map_or_else(|| across(venue_id, ""), |id| id.to_string()),
            name: venue,
            matrix: Matrix::default(),
            children: loose,
        });
    }
    layers
}

/// A frame with nothing of its own to write, that others may hang from.
fn is_group(pose: &NodePose) -> bool {
    pose.catalog_ref.is_none()
        && !matches!(
            pose.kind,
            NodeKind::Venue | NodeKind::Fixture | NodeKind::Array
        )
}

async fn read(path: PathBuf) -> Result<Vec<u8>, String> {
    tokio::fs::read(path)
        .await
        .map_err(|error| error.to_string())
}

/// Where in the file's world an object stands that Luma has at `world`, with
/// its MVR origin at `origin` in its own frame and `turn` between the two.
fn frame(world: DMat4, turn: DMat3, origin: DVec3) -> DAffine3 {
    let axes = stage_from_mvr();
    axes.inverse()
        * DAffine3::from_mat4(world)
        * DAffine3::from_mat3_translation(turn, origin)
        * axes
}

/// A file as it is.
fn whole(name: String) -> Geometry {
    Geometry {
        source: Source::File(name),
        matrix: Matrix::default(),
    }
}

/// How a model stands in its object, in the object's axes.
fn placed(placement: Placement) -> Matrix {
    let axes = DAffine3::from_mat3(MVR_FROM_MODEL);
    let placement = DAffine3::from_mat4(placement.matrix().as_dmat4());
    matrix(axes * placement * axes.inverse())
}

/// `local` without the noise of working it out, so that a file made from a
/// venue made from a file says the same as the first.
fn matrix(local: DAffine3) -> Matrix {
    // Adding zero makes one zero of the two.
    let round = |v: DVec3, per_step: f64| {
        v.to_array()
            .map(|v| (v * per_step).round() / per_step + 0.0)
    };
    Matrix([
        round(local.matrix3.x_axis, 1e12),
        round(local.matrix3.y_axis, 1e12),
        round(local.matrix3.z_axis, 1e12),
        round(local.translation, 1e7),
    ])
}

#[cfg(test)]
mod tests;
