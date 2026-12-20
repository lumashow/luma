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
use crate::models::fixtures::{Drive, PatchedFixture};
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

/// Per-head offsets for a fixture. Missing or invalid definitions of the
/// library are errors: inventing a single head would hide missing pixel
/// geometry. An import keeps a light whose file or mode Luma cannot use, so
/// that one gives no light, and the rest of its venue does.
///
/// Derived from the definition's physical block — a housing size and a pixel grid.
/// It carries no pivot or aperture geometry, so these are positions on the
/// housing face and nothing more.
fn head_offsets(resources_root: &Path, fixture: &PatchedFixture) -> Result<Heads, String> {
    let path = &fixture.fixture_path;
    // Its file has not reached this device: it gives no light here until it has.
    if crate::fixtures::imported::awaiting_file(path) {
        return Ok(Heads::None);
    }
    let mode_name = &fixture.mode_name;
    let found = crate::fixtures::placed(resources_root, path)
        .map_err(|error| format!("Failed to load fixture definition {path}: {error}"))
        .and_then(|definition| {
            if definition.modes.iter().any(|mode| mode.name == *mode_name) {
                Ok(definition)
            } else {
                Err(format!("Fixture definition {path} has no mode {mode_name}"))
            }
        });
    let imported = path.is_empty() || crate::fixtures::imported::is_path(path);
    let definition = match found {
        Ok(definition) => definition,
        Err(error) if imported || fixture.at_breaks() => {
            log::warn!("[ctx] {} gives no light: {error}", fixture.id);
            return Ok(Heads::None);
        }
        Err(error) => return Err(error),
    };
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
        let geom = match head_offsets(resources_root, fixture)? {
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
    use crate::models::fixtures::Patch;

    fn light(path: &str, mode: &str) -> PatchedFixture {
        PatchedFixture {
            id: "light".into(),
            uid: None,
            venue_id: "room".into(),
            fixture_number: None,
            multipatch_of: None,
            patch: Patch::Unpatched,
            num_channels: 7,
            manufacturer: String::new(),
            model: String::new(),
            mode_name: mode.into(),
            fixture_path: path.into(),
            label: None,
            address_pinned: false,
            invert_pan: false,
            invert_tilt: false,
        }
    }

    #[test]
    fn a_fixture_whose_file_is_still_to_come_gives_no_light() {
        let hash = crate::sync::venue_files::FileHash::of(b"not downloaded");
        let path = crate::fixtures::imported::fixture_path("room", &hash, "Only");
        let heads = head_offsets(Path::new(""), &light(&path, "Only")).unwrap();
        assert!(matches!(heads, Heads::None));
    }

    /// A venue of two good lights, then of those and one for every way a light
    /// with several DMX breaks can be: the good ones answer alike in both.
    #[tokio::test]
    async fn a_light_that_cannot_be_driven_is_dark_alone() {
        use crate::database::local::groups;
        use crate::database::local::venue_access::{Read, VenueAccess, VenueResource, Write};
        use crate::dispatch::dispatch;
        use crate::fixtures::{gdtf::tests::breaks::wide_file, imported};
        use crate::stage_render::VenueGeometry;
        use crate::sync::venue_files::FileHash;

        const PAR: &str = "lib:chauvet/slimpar-64";
        let directory = tempfile::tempdir().unwrap();
        let resources = crate::resources::source_resources_root().expect("the shipped bundle");
        let services = crate::test_support::signed_in(directory.path(), resources.clone())
            .await
            .into_shared();
        let pool = &services.db.0;
        let args = serde_json::json!({ "name": "Room", "description": null });
        let venue = dispatch(&services, "create_venue", &args).await.unwrap();
        let venue = venue["id"].as_str().unwrap();

        // `Wide` is of 400 channels and 301; `Plain` is at one address, and is
        // one the reader of those refuses.
        let file = wide_file();
        let hash = FileHash::of(&file);
        let files = tempfile::tempdir().unwrap();
        std::fs::create_dir(files.path().join(venue)).unwrap();
        std::fs::write(files.path().join(venue).join(hash.as_str()), file).unwrap();
        imported::read_from(files.path().to_owned());
        let (gdtf, away) = (
            |mode| imported::fixture_path(venue, &hash, mode),
            imported::fixture_path(venue, &FileHash::of(b"not here"), "Wide"),
        );

        let hang = async |id: &str, path: &str, mode: &str, channels: i64, at: &str| {
            let (one, breaks) = match at.split_once(' ') {
                Some((universe, address)) => (Some((universe, address)), None),
                None => (None, Some(at).filter(|at| !at.is_empty())),
            };
            sqlx::query(
                "INSERT INTO fixtures (id, uid, venue_id, universe, address, num_channels,
                     manufacturer, model, mode_name, fixture_path, dmx_blocks)
                 VALUES (?, ?, ?, CAST(? AS INTEGER), CAST(? AS INTEGER), ?, '', '', ?, ?, ?)",
            )
            .bind(id)
            .bind(crate::test_support::TEST_OWNER)
            .bind(venue)
            .bind(one.map(|(universe, _)| universe))
            .bind(one.map(|(_, address)| address))
            .bind(channels)
            .bind(mode)
            .bind(path)
            .bind(breaks)
            .execute(pool)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO venue_nodes (id, uid, venue_id, kind, catalog_ref, parent_id, transform)
                 SELECT ?, uid, venue_id, 'fixture', nullif(?, ''), id, '[1,2,3,0,0,0,1]'
                 FROM venue_nodes WHERE venue_id = ? AND kind = 'venue'",
            )
            .bind(id)
            .bind(path)
            .bind(venue)
            .execute(pool)
            .await
            .unwrap();
            crate::database::local::venue_graph::rig_changed();
        };
        let cells = async || {
            let mut cells: Vec<(String, [f32; 3])> =
                resolve_primitive_ids(pool, venue, &resources).await;
            cells.sort_by(|a, b| a.0.cmp(&b.0));
            cells
        };

        hang("good a", PAR, "7ch", 7, "1 1").await;
        hang("good b", PAR, "7ch", 7, "1 8").await;
        let good = cells().await;
        assert_eq!(good.len(), 2);

        hang("bad away", &away, "Wide", 701, "[[0,3,1,400]]").await;
        hang("bad no file", "", "Wide", 701, "[[0,4,1,400]]").await;
        hang("bad no mode", &gdtf("Gone"), "Gone", 701, "[[0,5,1,400]]").await;
        hang("bad name", &gdtf("Wide"), "Plain", 701, "[[0,6,1,400]]").await;
        hang(
            "bad one address",
            &gdtf("Plain"),
            "Plain",
            2,
            "[[0,7,1,1],[1,7,2,1]]",
        )
        .await;
        hang("bad library", PAR, "Gone", 14, "[[0,8,1,7],[1,8,8,7]]").await;
        hang("bad single", &gdtf("Plain"), "Plain", 1, "9 1").await;
        assert_eq!(cells().await, good);

        // The same wash and two pixels exist whether all, some or none of
        // the mode's breaks have an address.
        hang("split unpatched", &gdtf("Wide"), "Wide", 701, "").await;
        assert_eq!(cells().await.len(), good.len() + 3);
        let both = "[[0,10,1,400],[1,11,1,301]]";
        hang("split", &gdtf("Wide"), "Wide", 701, both).await;
        hang("split part", &gdtf("Wide"), "Wide", 701, "[[1,12,1,301]]").await;
        let all = cells().await;
        let (split, rest): (Vec<_>, Vec<_>) =
            all.into_iter().partition(|(id, _)| id.starts_with("split"));
        assert_eq!(rest, good);
        assert_eq!(split.len(), 9);
        for part in split.chunks(3) {
            assert!(part[0].1 != part[1].1 && part[1].1 != part[2].1 && part[0].1 != part[2].1);
        }

        // A previously unresolved MVR light stands at the model's origin.
        // Discovering its GDTF later must not add a second housing there.
        hang("stand-in", &gdtf("Wide"), "Wide", 0, "").await;
        sqlx::query("UPDATE venue_nodes SET catalog_ref = NULL WHERE id = 'stand-in'")
            .execute(pool)
            .await
            .unwrap();

        // The stage has the same cells, and a group can hold one of them.
        let room = VenueResource::Venue(venue);
        let mut access = VenueAccess::<Write>::write(pool, room).await.unwrap();
        let group = groups::create_group(&mut access, Some("pixel"), None, None, None).await;
        let group = group.unwrap().id;
        groups::add_member_to_group(&mut access, "split", &group, 2)
            .await
            .unwrap();
        access.commit().await.unwrap();
        crate::database::local::venue_graph::rig_changed();
        let mut access = VenueAccess::<Read>::read(pool, room).await.unwrap();
        let selection = Selection::Groups(vec![group]);
        let none = ProjectorMode::None;
        let one =
            resolve_selection_primitives_with_access(&mut access, &resources, &selection, none);
        let one: Vec<_> = one.await.unwrap().into_iter().map(|p| p.id).collect();
        assert_eq!(one, ["split:2"]);
        let stage = VenueGeometry::read(&mut access, &resources).await.unwrap();
        let row = stage.fixtures.iter().find(|f| f.id == "split").unwrap();
        assert_eq!(stage.cells(row), 3);
        let (scene, _) = stage.scene();
        assert!(scene.pieces.iter().any(|p| p.id == "stand-in"));
        assert!(!scene.fixtures.iter().any(|f| f.id == "stand-in"));
        for id in ["split", "split part", "split unpatched"] {
            assert!(scene.fixtures.iter().any(|f| f.id == id));
        }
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
        assert!(head_offsets(&valid, &light(&path, "7ch")).is_ok());
        assert!(head_offsets(&valid, &light(&path, "unknown"))
            .unwrap_err()
            .contains("no mode unknown"));
        let error = head_offsets(&missing, &light(&path, "7ch")).unwrap_err();
        assert!(error.contains(&path));
        assert!(error.contains("Failed to load fixture definition"));
        let spec = crate::fixtures::library::spec_path(
            &crate::resources::fixture_library_root(Some(&missing)).unwrap(),
            PAR,
        );
        std::fs::create_dir_all(spec.parent().unwrap()).unwrap();
        std::fs::write(spec, "not a spec").unwrap();
        assert!(head_offsets(&missing, &light(&path, "7ch")).is_err());
    }

    #[test]
    fn a_hazer_makes_haze_and_has_no_heads_to_light() {
        let root = tempfile::tempdir().unwrap();
        for (path, mode) in [(
            crate::models::fixtures::HAZER_PATH,
            crate::models::fixtures::HAZER_MODE,
        )] {
            assert!(
                matches!(
                    head_offsets(root.path(), &light(path, mode)),
                    Ok(Heads::None)
                ),
                "{path}"
            );
        }
    }
}
