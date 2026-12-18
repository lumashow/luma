//! Shared physical-head resolution and resident track audio.
//! Score graphs load analyzed track sources through `track_features`.
//!
//! [`resolve_primitive_ids`] resolves a venue's whole rig to its heads and emits
//! `("{fixtureUuid}:{head}", world_position)` in a stable order.
//!
//! Geometry mirrors the legacy mapping exactly via `fixtures::layout`
//! (`head_geometry` + `fixture_kinematics::rig_position`).

use crate::audio::{
    load_or_decode_audio_shared, read_pcm_file, stereo_to_mono, write_pcm_file, SAMPLE_RATE,
};
use crate::eval::ResidentAudio;
use crate::fixtures::layout::{fixture_mount, head_geometry};
use crate::models::fixtures::Drive;
use crate::models::selection::Selection;
use crate::storage::StorageRoot;
use fixture_kinematics::{rig_position, FixtureGeometry};
use once_cell::sync::Lazy;
use sqlx::SqlitePool;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

/// Process-wide cache of decoded mono track audio, keyed by `track_hash`. The
/// context builder runs once per annotation, so without this a track with N
/// audio-reactive annotations would re-decode the whole file N times (the
/// minute-long composite). Samples are `Arc`-shared, so a hit is an O(1) clone.
/// Capped at a few tracks (decoded audio is tens of MB each).
static AUDIO_CACHE: Lazy<Mutex<HashMap<String, ResidentAudio>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));
const AUDIO_CACHE_MAX: usize = 8;

/// A fixture definition's heads: its cells, a laser projector's, whose
/// heads are laid out by the clip ([`crate::laser`]), or none for a hazer,
/// which makes haze and no light.
#[derive(Clone, Debug)]
enum Heads {
    Cells(FixtureGeometry),
    Projector,
    None,
}

/// Per-head offsets for a fixture definition. Missing or invalid definitions
/// are errors: inventing a single head would hide missing pixel geometry.
///
/// Derived from the definition's physical block — a housing size and a pixel grid.
/// It carries no pivot or aperture geometry, so these are positions on the
/// housing face and nothing more.
fn head_offsets(
    resources_root: &Path,
    fixture_path: &str,
    mode_name: &str,
) -> Result<Heads, String> {
    // Its file has not reached this device: it gives no light here until it has.
    if crate::fixtures::imported::awaiting_file(fixture_path) {
        return Ok(Heads::None);
    }
    let definition = crate::fixtures::definition(resources_root, fixture_path)
        .map_err(|error| format!("Failed to load fixture definition {fixture_path}: {error}"))?;
    if !definition.modes.iter().any(|mode| mode.name == mode_name) {
        return Err(format!(
            "Fixture definition {fixture_path} has no mode {mode_name}"
        ));
    }
    Ok(match definition.drive() {
        Drive::Laser => Heads::Projector,
        Drive::Haze => Heads::None,
        Drive::Dmx | Drive::Hue => Heads::Cells(head_geometry(&definition, mode_name)),
    })
}

/// Resolve the ordered `(primitive_id = "{fixtureUuid}:{head}", world_position)`
/// list of a venue's whole rig. Each fixture expands to all its heads via
/// `head_geometry` + `fixture_kinematics::rig_position`.
pub async fn resolve_primitive_ids(
    project_pool: &SqlitePool,
    venue_id: &str,
    resources_root: &Path,
) -> Vec<(String, [f32; 3])> {
    let Ok(mut access) = crate::database::local::venue_access::VenueAccess::<
        crate::database::local::venue_access::Read,
    >::read(
        project_pool,
        crate::database::local::venue_access::VenueResource::Venue(venue_id),
    )
    .await
    else {
        return Vec::new();
    };
    resolve_primitive_ids_with_access(&mut access, resources_root).await
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ProjectorMode {
    /// Exclude laser projectors (color and aim clips).
    None,
    /// Include each selected projector as one cell (`projector:0`), alongside
    /// ordinary fixtures (strobe clips).
    One,
    /// Include only laser projectors, with `count` points each (laser clips).
    Points(usize),
}

impl ProjectorMode {
    pub fn for_graph(graph: &luma_patterns::clip_graph::ClipGraph) -> Self {
        if let Some(laser) = graph.laser() {
            Self::Points(laser.count)
        } else if graph.output_kind() == Some(luma_patterns::clip_graph::Kind::Strobe) {
            Self::One
        } else {
            Self::None
        }
    }
}

/// Resolve the whole rig inside an already-authorized venue snapshot. Agent
/// bindings use this form so fixtures, groups, and positions cannot observe
/// different principals or database revisions within one manifest build.
pub async fn resolve_primitive_ids_with_access(
    access: &mut impl crate::database::local::venue_access::AuthorizedVenue,
    resources_root: &Path,
) -> Vec<(String, [f32; 3])> {
    match resolve_selection_primitives_with_access(
        access,
        resources_root,
        &Selection::all(),
        ProjectorMode::None,
    )
    .await
    {
        Ok(primitives) => primitives
            .into_iter()
            .map(|primitive| (primitive.id, primitive.position))
            .collect(),
        Err(error) => {
            log::warn!("[ctx] selection could not be resolved: {error}");
            Vec::new()
        }
    }
}

/// One selected head, or one point of a laser projector: where it hangs,
/// and `home`, the room direction its fixture points at rest (venue data
/// space, as `position`).
pub(crate) struct Primitive {
    pub id: String,
    pub position: [f32; 3],
    pub home: [f32; 3],
}

pub(crate) async fn resolve_selection_primitives_with_access(
    access: &mut impl crate::database::local::venue_access::AuthorizedVenue,
    resources_root: &Path,
    selection: &Selection,
    projectors: ProjectorMode,
) -> Result<Vec<Primitive>, String> {
    // One solve for the whole pre-pass: a primitive's position is where its
    // fixture hangs, and every selected fixture is a node of the same venue.
    let venue = crate::venue_graph::resolved(access, resources_root).await?;

    let root_buf = resources_root.to_path_buf();
    let fixtures = crate::services::groups::resolve_selection(&root_buf, access, selection).await?;

    let mut out = Vec::new();
    for resolved in &fixtures {
        let fixture = &resolved.fixture;
        // A fixture the solve cannot reach emits no primitives at all rather
        // than a stack of them at the origin.
        let Some(pose) = venue.pose(&fixture.id) else {
            continue;
        };
        let mount = fixture_mount(pose);
        let home = mount.normal().to_array();
        let geom = match head_offsets(resources_root, &fixture.fixture_path, &fixture.mode_name)? {
            Heads::Projector => {
                // Every point of a projector starts at the projector's true 3D
                // stage position; `split()` switches to 2D canvas coordinates.
                let pos = mount.position().to_array();
                let count = match projectors {
                    ProjectorMode::None => 0,
                    ProjectorMode::One => 1,
                    ProjectorMode::Points(n) => n,
                };
                for i in 0..count {
                    out.push(Primitive {
                        id: format!("{}:{}", fixture.id, i),
                        position: pos,
                        home,
                    });
                }
                continue;
            }
            Heads::None => continue,
            Heads::Cells(_) if matches!(projectors, ProjectorMode::Points(_)) => continue,
            Heads::Cells(geom) => geom,
        };
        let mut push = |i: usize| {
            out.push(Primitive {
                id: format!("{}:{}", fixture.id, i),
                position: rig_position(&geom, &mount, i).to_array(),
                home,
            });
        };
        match &resolved.heads {
            // Whole fixture: every head the definition lays out.
            None => (0..geom.cell_count()).for_each(&mut push),
            // Partial: only member heads (guard against stale indices).
            Some(heads) => heads
                .iter()
                .filter(|&&i| i < geom.cell_count())
                .for_each(|&i| push(i)),
        }
    }
    Ok(out)
}

/// Decode a track's mono resident audio. Three tiers: process-wide in-memory
/// cache (O(1) Arc clone) → on-disk mono PCM (fast read, skips decode/downmix)
/// → the shared stereo decode cache (then written to disk as mono).
pub(crate) fn load_track_audio_cached(
    storage: &StorageRoot,
    file_path: &str,
    track_hash: &str,
) -> Result<ResidentAudio, String> {
    if let Ok(cache) = AUDIO_CACHE.lock() {
        if let Some(hit) = cache.get(track_hash) {
            return Ok(hit.clone());
        }
    }
    let mono_path = storage.eval_mono_pcm_path(track_hash);

    // Disk tier: a small mono file from a previous session.
    let audio = match read_mono_pcm(&mono_path) {
        Some(audio) => audio,
        None => {
            let decoded = load_or_decode_audio_shared(Path::new(file_path), track_hash)
                .map_err(|error| format!("track audio unavailable at {file_path}: {error}"))?;
            let audio = Arc::new(stereo_to_mono(&decoded));
            if let Err(e) = write_pcm_file(&mono_path, &audio, SAMPLE_RATE, 1) {
                log::warn!("[ctx] failed to write mono audio cache: {e}");
            }
            audio
        }
    };

    if let Ok(mut cache) = AUDIO_CACHE.lock() {
        // Evict one entry when at capacity (LRU-ish; audio buffers are large).
        if cache.len() >= AUDIO_CACHE_MAX {
            if let Some(k) = cache.keys().next().cloned() {
                cache.remove(&k);
            }
        }
        cache.insert(track_hash.to_string(), audio.clone());
    }
    Ok(audio)
}

/// Eval-side adapter over the shared PCM reader. A missing or unreadable file,
/// or anything but mono at [`SAMPLE_RATE`], is a cache miss, not an error.
fn read_mono_pcm(path: &Path) -> Option<ResidentAudio> {
    if !path.exists() {
        return None;
    }
    let pcm = match read_pcm_file(path) {
        Ok(p) => p,
        Err(e) => {
            log::warn!("[ctx] ignoring unreadable pcm cache: {e}");
            return None;
        }
    };
    ((pcm.sample_rate, pcm.channels) == (SAMPLE_RATE, 1)).then(|| Arc::new(pcm.samples))
}

#[cfg(test)]
mod head_geometry_tests {
    use super::*;

    #[test]
    fn a_fixture_whose_file_is_still_to_come_gives_no_light() {
        let hash = crate::sync::venue_files::FileHash::of(b"not downloaded");
        let path = crate::fixtures::imported::fixture_path("room", &hash, "Only");
        let heads = head_offsets(Path::new(""), &path, "Only").unwrap();
        assert!(matches!(heads, Heads::None));
    }

    #[test]
    fn missing_definition_is_not_a_single_invented_head_or_a_cache_hit_from_another_root() {
        const PAR: &str = "chauvet/slimpar-64";
        let path = crate::fixtures::library::fixture_path(PAR);
        let valid = tempfile::tempdir().unwrap();
        let missing = tempfile::tempdir().unwrap();
        let valid = crate::test_support::resources_with(valid.path(), &[PAR]);
        let missing =
            crate::test_support::resources_with(missing.path(), &["chauvet/rogue-r2-spot"]);
        assert!(head_offsets(&valid, &path, "7ch").is_ok());
        assert!(head_offsets(&valid, &path, "unknown")
            .unwrap_err()
            .contains("no mode unknown"));
        let error = head_offsets(&missing, &path, "7ch").unwrap_err();
        assert!(error.contains(&path));
        assert!(error.contains("Failed to load fixture definition"));
        let spec = crate::fixtures::library::spec_path(
            &crate::resources::fixture_library_root(Some(&missing)).unwrap(),
            PAR,
        );
        std::fs::create_dir_all(spec.parent().unwrap()).unwrap();
        std::fs::write(spec, "not a spec").unwrap();
        assert!(head_offsets(&missing, &path, "7ch").is_err());
    }

    #[test]
    fn a_hazer_makes_haze_and_has_no_heads_to_light() {
        let root = tempfile::tempdir().unwrap();
        for (path, mode) in [(
            crate::models::fixtures::HAZER_PATH,
            crate::models::fixtures::HAZER_MODE,
        )] {
            assert!(
                matches!(head_offsets(root.path(), path, mode), Ok(Heads::None)),
                "{path}"
            );
        }
    }
}
