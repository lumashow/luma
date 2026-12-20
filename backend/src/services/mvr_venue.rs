//! A venue made from an MVR file. Once it is made, the venue is all there is:
//! the archive is not kept, and [`super::mvr_export`] writes a new one from the
//! venue like any other.
//!
//! Every fixture has a node and a fixture row, including lights without an
//! address. The row names the GDTF even when its mode is unsupported. The
//! node then draws a model from the scene or a placeholder. Groups have
//! neither a fixture row nor a model.
//!
//! Import needs server format 10 for split addresses, fixture settings,
//! roles, geometry links and shared model placements.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::Cursor;

use luma_mvr::Mvr;
use luma_scene::asset::ModelRef;
use luma_scene::patch::Blocks;
use luma_scene::venue::{Attachment, Edge, NodeKind};
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use uuid::Uuid;

use crate::database::local::{venue_graph as venue_graph_db, venues};
use crate::error::CommandError;
use crate::fixtures::gdtf::Note;
use crate::fixtures::imported;
use crate::models::fixtures::{Patch, PatchedFixture};
use crate::models::venue_graph::{NodeRole, VenueGraphRows, VenueNode};
use crate::models::venues::Venue;
use crate::mvr_import::models::{self, Models};
use crate::mvr_import::{self, Warning};
use crate::services::stage_ops::{self, MODEL_MEDIA_TYPE};
use crate::sync::venue_files::{FileHash, VenueFiles};
use crate::venue_graph;

pub struct Imported {
    pub venue: Venue,
    pub left_out: LeftOut,
}

/// What the venue does not have or do as the file says.
#[derive(Debug, Default)]
pub struct LeftOut {
    /// By object, named for a person.
    pub objects: Vec<(String, Warning)>,
    /// What is drawn otherwise than in the file: why, and of what.
    pub models: BTreeSet<(String, String)>,
    /// What Luma does not act on in each patched mode, by fixture type.
    pub notes: Vec<(String, Vec<Note>)>,
    /// The names of what the scene says besides its objects, and of the files
    /// in the archive that none of them use.
    pub ignored: Vec<String>,
}

#[cfg(test)]
pub(crate) async fn import(
    pool: &SqlitePool,
    files: &VenueFiles,
    owner: &str,
    name: &str,
    bytes: Vec<u8>,
) -> Result<Imported, CommandError> {
    let scene = tokio::task::spawn_blocking(move || Scene::read(bytes))
        .await
        .map_err(|error| CommandError::Internal(error.to_string()))?
        .map_err(CommandError::Invalid)?;
    commit(pool, files, owner, name, scene).await
}

/// The scene reviewed by the caller, including its files, commits as a unit.
/// The source path may no longer contain the same show.
pub(crate) async fn commit(
    pool: &SqlitePool,
    files: &VenueFiles,
    owner: &str,
    name: &str,
    scene: Scene,
) -> Result<Imported, CommandError> {
    let mut staged = Vec::with_capacity(scene.files.len());
    for file in scene.files {
        staged.push((
            files.stage(Cursor::new(file.data)).await?,
            file.name,
            file.media_type,
        ));
    }

    let mut access = venues::begin_venue(pool, name, None).await?;
    if access.principal() != owner {
        return Err(CommandError::Unauthorized(
            "The account changed during the MVR import".into(),
        ));
    }
    let venue_id = access.venue_id().to_owned();
    let root = venue_graph_db::root_id(&mut access)
        .await?
        .ok_or_else(|| CommandError::Internal("the new venue has no root".into()))?;
    let (rows, patch) = rows(scene.objects, &venue_id, &root);
    // Files before the rows that name them: that is the order they sync in.
    for (staged, name, media_type) in staged {
        files.add(&mut access, staged, &name, media_type).await?;
    }
    stage_ops::restore_rows(&mut access, &rows, &patch).await?;
    let venue = venues::get_venue(&mut access).await?;
    venue_graph::commit_graph(access).await?;
    Ok(Imported {
        venue,
        left_out: scene.left_out,
    })
}

/// An MVR as what a venue holds, before there is a venue.
pub(crate) struct Scene {
    /// A parent comes before its children.
    objects: Vec<Object>,
    files: Vec<File>,
    pub(crate) left_out: LeftOut,
}

struct Object {
    kind: NodeKind,
    uuid: String,
    label: Option<String>,
    /// Index into [`Scene::objects`]. The room itself for `None`.
    parent: Option<usize>,
    held: Attachment,
    model: Option<ModelRef>,
    role: Option<NodeRole>,
    light: Option<Light>,
}

struct Light {
    number: Option<String>,
    /// The UUID in the file of the fixture whose number it goes by.
    multipatch: Option<String>,
    gdtf: Option<FileHash>,
    mode: String,
    manufacturer: String,
    model: String,
    channels: i64,
    has_definition: bool,
    blocks: Option<Blocks>,
    invert_pan: bool,
    invert_tilt: bool,
    /// The id in the file of the focus point it is aimed at.
    focus: Option<String>,
}

struct File {
    name: String,
    media_type: &'static str,
    data: Vec<u8>,
}

impl Scene {
    pub(crate) fn read(bytes: Vec<u8>) -> Result<Self, String> {
        let mvr = Mvr::read(bytes).map_err(|error| error.to_string())?;
        let plan = mvr_import::plan(&mvr)?;
        let Models {
            files: drawn,
            of,
            lost,
            mut used,
        } = models::models(&mvr, &plan)?;

        // Files that turn out to be the same are one file of the venue.
        let mut files = Vec::new();
        let mut held = HashSet::new();
        let mut hashes = Vec::with_capacity(drawn.len());
        for file in drawn {
            let hash = FileHash::of(&file.data);
            hashes.push(hash.clone());
            if held.insert(hash) {
                files.push(File {
                    name: file.name,
                    media_type: MODEL_MEDIA_TYPE,
                    data: file.data,
                });
            }
        }

        let mut sources = HashMap::new();
        for (name, data) in plan.files {
            used.insert(name.clone());
            let hash = FileHash::of(&data);
            sources.insert(name.clone(), hash.clone());
            if held.insert(hash) {
                files.push(File {
                    name,
                    media_type: imported::MEDIA_TYPE,
                    data,
                });
            }
        }

        let mut notes = BTreeMap::new();
        let mut objects: Vec<Object> = Vec::new();
        let mut warnings = Vec::new();
        for (node, model) in plan.nodes.iter().zip(of) {
            let object = node.object;
            let light = node.fixture.as_ref().map(|fixture| {
                let mode = object.gdtf_mode.clone().unwrap_or_default();
                let spec = object.gdtf_spec.as_deref().unwrap_or_default();
                let gdtf = sources
                    .get(spec)
                    .or_else(|| sources.get(&format!("{spec}.gdtf")))
                    .cloned();
                let definition = fixture.definition.as_ref().map(|id| {
                    let definition = &plan.definitions[id];
                    notes.entry(id.clone()).or_insert_with(|| {
                        let import = definition.library.as_ref()?.import.as_ref()?;
                        let name = format!("{} ({mode})", definition.model);
                        Some((name, import.notes.clone()))
                    });
                    definition
                });
                Light {
                    number: object.fixture_id.clone(),
                    multipatch: object.multipatch.clone(),
                    gdtf,
                    mode,
                    manufacturer: definition
                        .map(|d| d.manufacturer.clone())
                        .unwrap_or_default(),
                    model: definition.map_or_else(|| spec.to_owned(), |d| d.model.clone()),
                    channels: fixture.channels as i64,
                    has_definition: node.has_definition(),
                    blocks: fixture.patch.clone(),
                    invert_pan: object.invert_pan,
                    invert_tilt: object.invert_tilt,
                    focus: fixture.focus.map(|i| plan.nodes[i].object.uuid.clone()),
                }
            });

            let name = node.name();
            let mut warn = |warning| warnings.push((name.clone(), warning));
            node.warnings.iter().cloned().for_each(&mut warn);
            if Uuid::try_parse(&object.uuid).map_or(true, |uuid| uuid.is_nil()) {
                warn(Warning::NewId);
            }

            let kind = match object.kind.as_str() {
                "Layer" if object.parent.is_some() => {
                    return Err(format!("{name} is a nested layer"))
                }
                "Layer" => NodeKind::Layer,
                "GroupObject" => NodeKind::Group,
                "Fixture" => NodeKind::Fixture,
                _ => NodeKind::Piece,
            };
            if matches!(kind, NodeKind::Layer | NodeKind::Group) && model.is_some() {
                return Err(format!("{name} has a model directly on a layer or group"));
            }
            objects.push(Object {
                kind,
                uuid: object.uuid.clone(),
                label: Some(object.name.clone()).filter(|name| !name.is_empty()),
                parent: object.parent,
                held: Attachment::Free {
                    at: node.local,
                    geometry: node.geometry.clone(),
                },
                model: model.map(|(file, placement)| ModelRef {
                    file: hashes[file].clone(),
                    placement,
                }),
                role: node.role,
                light,
            });
        }

        let entries = mvr.file_names().map_err(|error| error.to_string())?;
        let mut unused: Vec<_> = entries
            .into_iter()
            .filter(|name| name != luma_mvr::SCENE && !name.ends_with('/') && !used.contains(name))
            .collect();
        unused.sort();
        Ok(Self {
            objects,
            files,
            left_out: LeftOut {
                objects: warnings,
                models: lost,
                notes: notes.into_values().flatten().collect(),
                ignored: mvr.ignored().iter().cloned().chain(unused).collect(),
            },
        })
    }
}

/// The rows of a venue that holds `objects`.
fn rows(objects: Vec<Object>, venue_id: &str, root: &str) -> (VenueGraphRows, Vec<PatchedFixture>) {
    let node = |id: String, kind: NodeKind, catalog_ref, label, placement| VenueNode {
        id,
        venue_id: venue_id.to_owned(),
        kind: kind.as_str().to_owned(),
        catalog_ref,
        label,
        placement,
        role: None,
        focus: None,
    };
    let mut nodes = vec![node(root.to_owned(), NodeKind::Venue, None, None, None)];
    let mut patch = Vec::new();
    // Slot zero counts layers. Each other slot counts the children
    // of the corresponding node, even when its subtree is interleaved.
    let mut next = vec![0u32; objects.len() + 1];
    for object in objects {
        let id = across(venue_id, &object.uuid);
        let parent = object.parent.map_or(0, |p| p + 1);
        let edge = Edge {
            parent: nodes[parent].id.clone(),
            attachment: object.held,
            sibling_order: Some(next[parent]),
        };
        next[parent] += 1;
        let label = object.label;
        let light = object.light.as_ref();
        let focus = light.and_then(|light| light.focus.as_deref());
        let focus = focus.map(|point| across(venue_id, point));
        let model = object.model.map(|model| model.to_string());
        let catalog_ref = match object.light {
            None => model,
            Some(light) => {
                let path = light
                    .gdtf
                    .as_ref()
                    .map(|hash| imported::fixture_path(venue_id, hash, &light.mode));
                let looks = if light.has_definition {
                    path.clone()
                } else {
                    model
                };
                patch.push(PatchedFixture {
                    id: id.clone(),
                    uid: None,
                    fixture_number: light.number,
                    multipatch_of: light.multipatch.map(|of| across(venue_id, &of)),
                    venue_id: venue_id.to_owned(),
                    address_pinned: light.blocks.is_some(),
                    patch: light.blocks.map_or(Patch::Unpatched, Patch::At),
                    num_channels: light.channels,
                    manufacturer: light.manufacturer,
                    model: light.model,
                    mode_name: light.mode,
                    fixture_path: path.unwrap_or_default(),
                    label: label.clone(),
                    invert_pan: light.invert_pan,
                    invert_tilt: light.invert_tilt,
                });
                looks
            }
        };
        nodes.push(VenueNode {
            role: object.role,
            focus,
            ..node(id, object.kind, catalog_ref, label, Some(edge))
        });
    }
    let rows = VenueGraphRows {
        nodes,
        ..VenueGraphRows::default()
    };
    (rows, patch)
}

/// The id in an MVR of the node `id` of a venue, and the id in the venue of the
/// object `id` of an MVR.
///
/// An object keeps its UUID from the file it came in to the files that the
/// venue goes out in, however the venue is edited, or the programs at either
/// end could not tell that they speak of one object. It cannot be the node's
/// own, because the same file may be imported twice and no two nodes share an
/// id. So each venue turns over bits of its own, and turning them again gives
/// the UUID back. An id that is not a UUID, which an array's members have too,
/// is hashed into one for good.
pub(crate) fn across(venue_id: &str, id: &str) -> String {
    let digest = |text: String| {
        let mut bytes = [0; 16];
        bytes.copy_from_slice(&Sha256::digest(text)[..16]);
        bytes
    };
    match Uuid::try_parse(id) {
        Ok(uuid) if !uuid.is_nil() => {
            let mut turned = u128::from_be_bytes(digest(venue_id.to_owned()));
            // The bits that say which kind of UUID it is.
            turned &= !(0xf << 76 | 0b11 << 62);
            Uuid::from_u128(uuid.as_u128() ^ turned)
        }
        _ => uuid::Builder::from_custom_bytes(digest(format!(
            "{venue_id}/{}",
            id.to_ascii_lowercase()
        )))
        .into_uuid(),
    }
    .to_string()
}

#[cfg(test)]
pub(crate) mod tests;
