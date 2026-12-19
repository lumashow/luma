//! A venue's native rig as a new MVR scene: what stands in the room where the
//! solved venue has it, with its patch. It places things so that
//! [`crate::mvr_import::plan`] puts them back where they were.
//!
//! Every object is directly in the layer, placed in the venue's frame: some
//! readers ignore the matrix of a group or parent when placing a fixture.
//!
//! Written: fixtures imported from GDTF, with the file's own bytes; pieces
//! that are one GLB, which is a venue file (`glb:<sha256>`) or a catalog mesh;
//! and generated truss, as a GLB of the mesh the stage draws. Anything else in the room is [`Omitted`], and a file without it is made
//! only for a caller that asks for one.
//!
//! The scene holds placements and patch, so what Luma keeps beside those is
//! not listed: groups, what hangs from what, the room and its surroundings,
//! and Luma's own materials on catalog meshes. A fixture's rest aim is part of its pose.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use glam::{DAffine3, DMat3, DMat4, DVec3};
use luma_mvr::{Address, Content, Fixture, Layer, Matrix, Mvr, SceneNode};
use luma_render::materials::ALUMINIUM;
use luma_scene::asset::{AssetRef, ModelRef};
use luma_scene::catalog::{node_params, Geometry};
use luma_scene::mesh::export::glb;
use luma_scene::patch::UNIVERSE_SIZE;
use luma_scene::venue::{NodePose, Params, Warning};
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use uuid::Uuid;

use crate::database::local::venue_access::{Read, VenueAccess, VenueResource};
use crate::database::local::{fixtures as fixtures_db, venues as venues_db};
use crate::fixtures::imported::{self, Modes};
use crate::models::fixtures::PatchedFixture;
use crate::mvr_import::stage_from_mvr;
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
        modes: HashMap::new(),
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
    let mut patch = fixtures_db::get_patched_fixtures(&mut access).await?;
    drop(access);

    let mut nodes = Vec::new();
    let mut omitted = Vec::new();
    let mut omit = |node: &str, name: String, why| {
        omitted.push(Omitted {
            node: node.to_owned(),
            name,
            why,
        });
    };

    // Fixture IDs count through the patch in address order, omitted or not,
    // then through the lights that are not in it.
    patch.sort_by_cached_key(|row| {
        let footprint = row.footprint();
        (footprint.is_none(), footprint, row.id.clone())
    });
    for (number, row) in (1..).zip(&patch) {
        let name = row.label.clone().unwrap_or_else(|| row.model.clone());
        let written = match solved.pose(&row.id) {
            Some(pose) => assets.fixture(row, pose, number),
            None => Err(Why::NotInRoom),
        };
        match written {
            Ok((matrix, content)) => nodes.push(SceneNode {
                uuid: uuid(&row.id),
                name,
                matrix,
                content,
            }),
            Err(why) => omit(&row.id, name, why),
        }
    }

    for pose in solved.poses().filter(|pose| pose.is_set_piece()) {
        let asset = pose.asset();
        let name = pose.label.clone().unwrap_or_else(|| {
            asset.as_ref().and_then(AssetRef::piece).map_or_else(
                || pose.catalog_ref.clone().unwrap_or_default(),
                |piece| piece.display_name.to_owned(),
            )
        });
        match assets.model(asset, &pose.params).await {
            Ok(file) => nodes.push(SceneNode {
                uuid: uuid(&pose.node),
                name,
                matrix: matrix(pose.world, DVec3::ZERO),
                content: Content::SceneObject(vec![file]),
            }),
            Err(why) => omit(&pose.node, name, why),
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
    let layer = Layer {
        uuid: uuid(venue_id),
        name: venue.name,
        children: nodes,
    };
    let archive = assets.archive;
    let mvr = tokio::task::spawn_blocking(move || Mvr::new(&layer, &archive))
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
    /// Each GDTF of the venue, read once.
    modes: HashMap<FileHash, Result<Modes, String>>,
}

impl Assets<'_> {
    fn fixture(
        &self,
        row: &PatchedFixture,
        pose: &NodePose,
        number: u32,
    ) -> Result<(Matrix, Content), Why> {
        let named = imported::parse(&row.fixture_path).ok_or(Why::NoGdtf)?;
        let modes = self
            .modes
            .get(&named.hash)
            .ok_or_else(|| Why::Unreadable("it was patched during the export".into()))?
            .as_ref()
            .map_err(|why| Why::Unreadable(why.clone()))?;
        let definition = modes
            .get(named.mode)
            .ok_or_else(|| Why::Unreadable("the file has no such mode".into()))?
            .as_ref()
            .map_err(|why| Why::Unreadable(why.clone()))?;
        let base_plate = definition
            .library
            .as_ref()
            .and_then(|library| library.import.as_ref())
            .map_or(DVec3::ZERO, |import| import.drawn.base_plate.as_dvec3());
        let addresses = match row.footprint() {
            None => vec![],
            Some(at) => {
                let universe = u32::from(at.universe())
                    .checked_sub(1)
                    .ok_or_else(|| Why::Unreadable("its address is not a DMX address".into()))?;
                vec![Address {
                    dmx_break: 0,
                    absolute: universe * u32::from(UNIVERSE_SIZE) + u32::from(at.address()),
                }]
            }
        };
        Ok((
            matrix(pose.world, base_plate),
            Content::Fixture(Fixture {
                gdtf: gdtf_name(&named.hash),
                mode: named.mode.to_owned(),
                fixture_id: number.to_string(),
                addresses,
            }),
        ))
    }

    /// Puts the venue's GDTF in the archive, and reads its modes.
    async fn gdtf(&mut self, hash: &FileHash) -> Result<Modes, String> {
        let bytes = read(self.venue_file(hash).await?).await?;
        let modes = imported::lower(&bytes, hash)?;
        self.archive.insert(gdtf_name(hash), bytes);
        Ok(modes)
    }

    /// The archive's name for the one GLB `asset` draws.
    async fn model(&mut self, asset: Option<AssetRef>, params: &Params) -> Result<String, Why> {
        let (name, path) = match asset.ok_or(Why::NoModel)? {
            AssetRef::Model(ModelRef::File(hash)) => {
                let path = self.venue_file(&hash).await.map_err(Why::Unreadable)?;
                (format!("{hash}.glb"), path)
            }
            AssetRef::Model(ModelRef::Object(_)) => return Err(Why::NoModel),
            AssetRef::Catalog(piece) => match piece.geometry {
                Geometry::Mesh { path } => {
                    let name = path.rsplit('/').next().unwrap_or(path);
                    (name.to_owned(), self.meshes.join(path))
                }
                Geometry::Procedural(family) => {
                    let part = node_params(family, params);
                    // Pieces built alike share the key, and so the file.
                    let name = format!("{}.glb", part.mesh_key().replace('/', "_"));
                    self.archive
                        .entry(name.clone())
                        .or_insert_with(|| glb(&part.mesh(), &ALUMINIUM));
                    return Ok(name);
                }
                Geometry::Assembly(_) => return Err(Why::NoModel),
            },
        };
        if !self.archive.contains_key(&name) {
            let bytes = read(path).await.map_err(Why::Unreadable)?;
            self.archive.insert(name.clone(), bytes);
        }
        Ok(name)
    }

    /// Where the venue's file is on this device.
    async fn venue_file(&self, hash: &FileHash) -> Result<PathBuf, String> {
        self.files
            .fetch(self.venue_id, hash)
            .await
            .map_err(|error| error.to_string())
    }
}

fn gdtf_name(hash: &FileHash) -> String {
    format!("{hash}.gdtf")
}

async fn read(path: PathBuf) -> Result<Vec<u8>, String> {
    tokio::fs::read(path)
        .await
        .map_err(|error| error.to_string())
}

/// The MVR placement of what stands at `world` on the stage, with its MVR
/// origin at `origin` in its own frame. MVR's object is half a turn about the
/// vertical from a Luma fixture's housing or GLB piece.
fn matrix(world: DMat4, origin: DVec3) -> Matrix {
    let half_turn = DMat3::from_diagonal(DVec3::new(-1.0, 1.0, -1.0));
    let axes = stage_from_mvr();
    let placed =
        DAffine3::from_mat4(world) * DAffine3::from_mat3_translation(half_turn, origin) * axes;
    let m = axes.inverse() * placed;
    let columns = [
        m.matrix3.x_axis,
        m.matrix3.y_axis,
        m.matrix3.z_axis,
        m.translation,
    ];
    Matrix(columns.map(|c| c.to_array()))
}

/// A node's id is a UUID, except an array member's (`<array>#<index>`), which
/// is hashed into one.
fn uuid(id: &str) -> String {
    Uuid::try_parse(id)
        .unwrap_or_else(|_| {
            let mut bytes = [0; 16];
            bytes.copy_from_slice(&Sha256::digest(id)[..16]);
            Uuid::from_bytes(bytes)
        })
        .to_string()
}

#[cfg(test)]
mod tests;
