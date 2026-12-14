use luma_patterns::{standard_library, Score};

use crate::database::local::tracks::Grid;
use crate::models::beat_grid::BeatGrid;

#[derive(Clone, Copy)]
enum Song<'a> {
    Track(Grid<'a>),
    Deck {
        grid: &'a BeatGrid,
        audio: &'a std::path::Path,
        hash: &'a str,
    },
}

pub(crate) async fn prepare_deck_scene(
    access: &mut impl crate::database::local::venue_access::AuthorizedVenue,
    resources_root: &std::path::Path,
    storage: &crate::storage::StorageRoot,
    controls: &crate::controls::ControlBanks,
    grid: &BeatGrid,
    audio: &std::path::Path,
    hash: &str,
    score: &Score,
) -> Result<crate::eval::Scene, String> {
    let SceneData { scene, rig, .. } = prepare_scene_data(
        access,
        resources_root,
        storage,
        controls,
        Song::Deck { grid, audio, hash },
        score,
        false,
        None,
    )
    .await?;
    scene.aim(rig, crate::eval::aim::LookAhead::Deferred)
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn prepare_scene(
    access: &mut impl crate::database::local::venue_access::AuthorizedVenue,
    resources_root: &std::path::Path,
    storage: &crate::storage::StorageRoot,
    controls: &crate::controls::ControlBanks,
    timing: Grid<'_>,
    score: &Score,
    look: crate::eval::aim::LookAhead,
    previous: Option<&crate::eval::Scene>,
) -> Result<crate::eval::Scene, String> {
    let SceneData { scene, rig, .. } = prepare_scene_data(
        access,
        resources_root,
        storage,
        controls,
        Song::Track(timing),
        score,
        false,
        previous,
    )
    .await?;
    scene.aim(rig, look)
}

struct SceneData {
    scene: crate::eval::Scene,
    rig: crate::eval::aim::Rig,
    cells: std::collections::BTreeMap<String, Vec<luma_patterns::Cell>>,
}

/// `single` is a one-clip preview: it keeps a clip that lights no cells and
/// fails with the clip's error. A whole score instead leaves out each clip
/// that fails, logs why, and plays the rest, so one bad clip never darkens
/// the score.
///
/// A clip keeps the plan `previous` compiled from the same inputs, when it
/// holds one: an edit to one clip of hundreds compiles one.
#[allow(clippy::too_many_arguments)]
async fn prepare_scene_data(
    access: &mut impl crate::database::local::venue_access::AuthorizedVenue,
    resources_root: &std::path::Path,
    storage: &crate::storage::StorageRoot,
    controls: &crate::controls::ControlBanks,
    song: Song<'_>,
    score: &Score,
    single: bool,
    previous: Option<&crate::eval::Scene>,
) -> Result<SceneData, String> {
    let library = standard_library();
    if single {
        score
            .validate(&library)
            .map_err(|error| error.to_string())?;
    }
    let skip = |error: String| -> Result<(), String> {
        if single {
            return Err(error);
        }
        log::warn!("score clip left out of the scene: {error}");
        Ok(())
    };
    if score.clips.is_empty() {
        return Ok(SceneData {
            scene: crate::eval::Scene::default(),
            rig: Default::default(),
            cells: Default::default(),
        });
    }
    let grid = match song {
        Song::Track(timing) => crate::database::local::tracks::get_track_beats_for_connection(
            access.connection(),
            timing,
        )
        .await?
        .ok_or("analyze the track before placing effects on its musical grid")?,
        Song::Deck { grid, .. } => grid.clone(),
    };
    let clock = grid.timeline().map_err(|error| error.to_string())?;
    let audio = match song {
        Song::Track(timing) => {
            crate::database::local::tracks::get_track_path_and_hash_for_connection(
                access.connection(),
                timing.track_id(),
            )
            .await
            .ok()
            .map(|track| track.track_hash)
        }
        Song::Deck { hash, .. } => Some(hash.to_owned()),
    };
    // What every plan is compiled from besides its own clip and cells.
    let shared = digest(&(
        access.venue_id(),
        serde_json::to_string(&grid).map_err(|error| error.to_string())?,
        audio,
    ));
    use rayon::prelude::*;
    // Each clip is digested and checked when it changes; one the last scene
    // was built from keeps both. A clip that fails its checks is left out
    // before anything is resolved for it.
    let clips: Vec<_> = score.clips.iter().collect();
    let digested = clips
        .into_par_iter()
        .map(|(id, clip)| {
            let digested = match previous
                .and_then(|scene| scene.clip(id))
                .filter(|was| was.clip == *clip)
            {
                Some(was) => std::sync::Arc::clone(was),
                None => std::sync::Arc::new(crate::eval::Digested {
                    clip: clip.clone(),
                    digest: digest(
                        &serde_json::to_string(clip).map_err(|error| error.to_string())?,
                    ),
                    checked: Score::validate_clip(&library, id, clip)
                        .map_err(|error| error.to_string()),
                }),
            };
            Ok((id, clip, digested))
        })
        .collect::<Result<Vec<_>, String>>()?;
    // A selection is resolved, and its cells digested, once however many
    // clips light it.
    let mut domains: Vec<(Vec<luma_patterns::Cell>, u64)> = Vec::new();
    let mut domain_of = std::collections::BTreeMap::new();
    let mut selected = Vec::new();
    let mut digests = std::collections::HashMap::new();
    for (id, clip, digested) in digested {
        digests.insert(id.clone(), std::sync::Arc::clone(&digested));
        if let Err(error) = &digested.checked {
            log::warn!("score clip left out of the scene: {error}");
            continue;
        }
        let projectors = crate::eval::context::ProjectorMode::for_graph(&clip.graph);
        let key = (
            serde_json::to_string(&clip.selection).map_err(|error| error.to_string())?,
            projectors,
        );
        let domain = match domain_of.get(&key) {
            Some(&domain) => domain,
            None => {
                let cells = super::composable_patterns::resolve_cells(
                    access,
                    resources_root,
                    std::slice::from_ref(&clip.selection),
                    projectors,
                )
                .await?;
                let cells_digest =
                    digest(&serde_json::to_string(&cells).map_err(|error| error.to_string())?);
                domains.push((cells, cells_digest));
                domain_of.insert(key, domains.len() - 1);
                domains.len() - 1
            }
        };
        if domains[domain].0.is_empty() && !single {
            continue;
        }
        selected.push((id, clip, domain, digested));
    }
    // Clips are prepared and compiled side by side: a score has hundreds, and
    // each is independent of the rest. `at` keeps the score's order, which is
    // the painting order among clips of one z.
    let kept: std::collections::HashMap<u64, &std::sync::Arc<crate::eval::Plan>> = previous
        .into_iter()
        .flat_map(|scene| &scene.annotations)
        .filter_map(|annotation| Some((annotation.plan.source?, &annotation.plan)))
        .collect();
    let mut compiled = Vec::new();
    let mut fresh = Vec::new();
    for (at, (id, clip, domain, digested)) in selected.into_iter().enumerate() {
        let source = digest(&(shared, digested.digest, domains[domain].1));
        match kept.get(&source) {
            Some(plan) => compiled.push((
                at,
                crate::eval::CompiledAnnotation {
                    span: plan.span,
                    plan: std::sync::Arc::clone(plan),
                    z_index: clip.z_index,
                    blend_mode: clip.blend_mode,
                },
            )),
            None => fresh.push((at, id, clip, domain, source)),
        }
    }
    let prepared: Vec<_> = fresh
        .into_par_iter()
        .map(|(at, id, clip, domain, source)| {
            let prepared = luma_patterns::PreparedGraph::new(
                &library,
                &clip.graph,
                luma_patterns::Frame {
                    cells: &domains[domain].0,
                    features: None,
                    beat: clip.start,
                    clip_start: clip.start,
                    clip_duration: clip.duration,
                    seed: clip.seed,
                },
            );
            (at, id, clip, domain, source, prepared)
        })
        .collect();
    let mut prepared_clips = Vec::new();
    let mut requests = Vec::new();
    for (at, id, clip, domain, source, prepared) in prepared {
        let prepared = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                skip(format!("clip {id}: {error}"))?;
                continue;
            }
        };
        for request in prepared.feature_requests() {
            if !requests.contains(request) {
                requests.push(request.clone());
            }
        }
        prepared_clips.push((at, id, clip, domain, source, prepared));
    }
    let features = if requests.is_empty() {
        None
    } else {
        Some(match song {
            Song::Track(timing) => {
                crate::eval::track_features::prepare(
                    access,
                    storage,
                    timing.track_id(),
                    &grid,
                    &requests,
                )
                .await?
            }
            Song::Deck { audio, hash, .. } => crate::eval::track_features::prepare_file(
                storage,
                &audio.to_string_lossy(),
                hash,
                &grid,
                &requests,
            )?,
        })
    };
    let controls = controls.venue(access.venue_id());
    let plans: Vec<_> = prepared_clips
        .into_par_iter()
        .map(|(at, id, clip, domain, source, prepared)| {
            let plan = || -> Result<crate::eval::Plan, String> {
                let prepared = prepared.with_controls(controls.clone());
                let prepared = match &features {
                    Some(features) => prepared
                        .with_features(features.clone())
                        .map_err(|error| error.to_string())?,
                    None => prepared,
                };
                let mut plan = crate::eval::lighting::compile_clip(
                    clip,
                    clock.clone(),
                    domains[domain].0.clone(),
                    prepared,
                )?;
                plan.source = Some(source);
                Ok(plan)
            };
            (at, id, clip, domain, plan())
        })
        .collect();
    let mut clip_cells = std::collections::BTreeMap::new();
    for (at, id, clip, domain, plan) in plans {
        let plan = match plan {
            Ok(plan) => plan,
            Err(error) => {
                skip(format!("clip {id}: {error}"))?;
                continue;
            }
        };
        clip_cells.insert(id.clone(), domains[domain].0.clone());
        compiled.push((
            at,
            crate::eval::CompiledAnnotation {
                span: plan.span,
                plan: std::sync::Arc::new(plan),
                z_index: clip.z_index,
                blend_mode: clip.blend_mode,
            },
        ));
    }
    compiled.sort_unstable_by_key(|(at, _)| *at);
    let compiled: Vec<_> = compiled
        .into_iter()
        .map(|(_, annotation)| annotation)
        .collect();
    let aimed: std::collections::BTreeSet<&str> = compiled
        .iter()
        .filter(|annotation| annotation.plan.outputs.aim)
        .flat_map(|annotation| annotation.plan.primitive_ids.iter().map(String::as_str))
        .collect();
    let rig = if aimed.is_empty() {
        crate::eval::aim::Rig::default()
    } else {
        crate::eval::aim::Rig::load(access, resources_root, aimed).await?
    };
    Ok(SceneData {
        scene: crate::eval::Scene::new(compiled).with_clips(digests),
        rig,
        cells: clip_cells,
    })
}

fn digest(value: &impl std::hash::Hash) -> u64 {
    use std::hash::Hasher;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

/// It never installs a scene on the output
/// engine; native previews retain it and sample any absolute track time.
#[derive(Debug)]
pub struct ClipPreview {
    pub scene: crate::eval::Scene,
    pub span: (f32, f32),
}

pub(crate) async fn prepare_clip_preview(
    access: &mut impl crate::database::local::venue_access::AuthorizedVenue,
    resources_root: &std::path::Path,
    storage: &crate::storage::StorageRoot,
    controls: &crate::controls::ControlBanks,
    timing: Grid<'_>,
    score: &Score,
    clip_id: &str,
) -> Result<ClipPreview, String> {
    Ok(prepare_single_clip(
        access,
        resources_root,
        storage,
        controls,
        timing,
        score,
        clip_id,
    )
    .await?
    .0)
}

async fn prepare_single_clip(
    access: &mut impl crate::database::local::venue_access::AuthorizedVenue,
    resources_root: &std::path::Path,
    storage: &crate::storage::StorageRoot,
    controls: &crate::controls::ControlBanks,
    timing: Grid<'_>,
    score: &Score,
    clip_id: &str,
) -> Result<(ClipPreview, Vec<luma_patterns::Cell>), String> {
    let clip = score
        .clips
        .get(clip_id)
        .ok_or_else(|| format!("unknown clip {clip_id}"))?;
    let mut single = score.clone();
    single.clips.retain(|id, _| id == clip_id);
    let SceneData {
        scene,
        rig,
        mut cells,
    } = prepare_scene_data(
        access,
        resources_root,
        storage,
        controls,
        Song::Track(timing),
        &single,
        true,
        None,
    )
    .await?;
    let scene = scene.with_rig(rig)?;
    let cells = cells.remove(clip_id).unwrap_or_default();
    let span = if let Some(annotation) = scene.annotations.first() {
        annotation.span
    } else {
        // Empty selections still have a real clip clock and can be scrubbed.
        let grid = crate::database::local::tracks::get_track_beats_for_connection(
            access.connection(),
            timing,
        )
        .await?
        .ok_or("analyze the track before previewing its musical grid")?;
        let clock = grid.timeline().map_err(|error| error.to_string())?;
        (
            clock.seconds_at(clip.start).map_err(|e| e.to_string())? as f32,
            clock
                .seconds_at(clip.start + clip.duration)
                .map_err(|e| e.to_string())? as f32,
        )
    };
    if !span.0.is_finite() || !span.1.is_finite() || span.1 <= span.0 {
        return Err("clip duration cannot be represented on the playback timeline".into());
    }
    Ok((ClipPreview { scene, span }, cells))
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipStrip {
    pub clip_id: String,
    pub preview: Result<crate::models::patterns::AnnotationPreview, String>,
}

pub(crate) async fn preview_clips(
    access: &mut impl crate::database::local::venue_access::AuthorizedVenue,
    resources_root: &std::path::Path,
    storage: &crate::storage::StorageRoot,
    timing: Grid<'_>,
    score: &Score,
    clip_ids: &[String],
) -> Result<Vec<ClipStrip>, String> {
    use rayon::prelude::*;
    let library = standard_library();
    let grid =
        crate::database::local::tracks::get_track_beats_for_connection(access.connection(), timing)
            .await?
            .ok_or("analyze the track before previewing its musical grid")?;
    let clock = grid.timeline().map_err(|error| error.to_string())?;
    let mut failed = Vec::new();
    let mut domains = std::collections::BTreeMap::new();
    let mut requests = Vec::new();
    let mut prepared_clips = Vec::new();
    for id in clip_ids {
        let fail = |error: String| ClipStrip {
            clip_id: id.clone(),
            preview: Err(error),
        };
        let Some(clip) = score.clips.get(id) else {
            failed.push(fail(format!("unknown clip {id}")));
            continue;
        };
        if let Err(error) = Score::validate_clip(&library, id, clip) {
            failed.push(fail(error.to_string()));
            continue;
        }
        let projectors = crate::eval::context::ProjectorMode::for_graph(&clip.graph);
        let key = (
            serde_json::to_string(&clip.selection).map_err(|error| error.to_string())?,
            projectors,
        );
        let cells = match domains.get(&key) {
            Some(cells) => Vec::<luma_patterns::Cell>::clone(cells),
            None => {
                match super::composable_patterns::resolve_cells(
                    access,
                    resources_root,
                    std::slice::from_ref(&clip.selection),
                    projectors,
                )
                .await
                {
                    Ok(cells) => {
                        domains.insert(key, cells.clone());
                        cells
                    }
                    Err(error) => {
                        failed.push(fail(error));
                        continue;
                    }
                }
            }
        };
        let prepared = match luma_patterns::PreparedGraph::new(
            &library,
            &clip.graph,
            luma_patterns::Frame {
                cells: &cells,
                features: None,
                beat: clip.start,
                clip_start: clip.start,
                clip_duration: clip.duration,
                seed: clip.seed,
            },
        ) {
            Ok(prepared) => prepared,
            Err(error) => {
                failed.push(fail(format!("clip {id}: {error}")));
                continue;
            }
        };
        for request in prepared.feature_requests() {
            if !requests.contains(request) {
                requests.push(request.clone());
            }
        }
        prepared_clips.push((id, clip, cells, prepared));
    }
    let features = if requests.is_empty() {
        None
    } else {
        Some(
            crate::eval::track_features::prepare(
                access,
                storage,
                timing.track_id(),
                &grid,
                &requests,
            )
            .await?,
        )
    };
    let mut compiled = Vec::new();
    for (id, clip, cells, prepared) in prepared_clips {
        let plan = match &features {
            Some(features) => prepared.with_features(features.clone()),
            None => Ok(prepared),
        }
        .map_err(|error| error.to_string())
        .and_then(|prepared| {
            crate::eval::lighting::compile_clip(clip, clock.clone(), cells.clone(), prepared)
                .map_err(|error| error.to_string())
        });
        match plan {
            Ok(plan) => compiled.push((id, clip, cells, plan)),
            Err(error) => failed.push(ClipStrip {
                clip_id: id.clone(),
                preview: Err(format!("clip {id}: {error}")),
            }),
        }
    }
    let aimed: std::collections::BTreeSet<&str> = compiled
        .iter()
        .filter(|(.., plan)| plan.outputs.aim)
        .flat_map(|(.., plan)| plan.primitive_ids.iter().map(String::as_str))
        .collect();
    let rig = if aimed.is_empty() {
        crate::eval::aim::Rig::default()
    } else {
        crate::eval::aim::Rig::load(access, resources_root, aimed).await?
    };
    let strips = compiled
        .into_par_iter()
        .map(|(id, clip, cells, plan)| {
            let span = plan.span;
            if !span.0.is_finite() || !span.1.is_finite() || span.1 <= span.0 {
                return ClipStrip {
                    clip_id: id.clone(),
                    preview: Err(
                        "clip duration cannot be represented on the playback timeline".into(),
                    ),
                };
            }
            let preview = crate::eval::Scene::new(vec![crate::eval::CompiledAnnotation {
                span,
                plan: std::sync::Arc::new(plan),
                z_index: clip.z_index,
                blend_mode: clip.blend_mode,
            }])
            .with_rig(rig.clone())
            .and_then(|scene| strip(id, clip, &scene, span, &cells));
            ClipStrip {
                clip_id: id.clone(),
                preview,
            }
        })
        .collect::<Vec<_>>();
    Ok(failed.into_iter().chain(strips).collect())
}

fn strip(
    clip_id: &str,
    clip: &luma_patterns::Clip,
    scene: &crate::eval::Scene,
    span: (f32, f32),
    cells: &[luma_patterns::Cell],
) -> Result<crate::models::patterns::AnnotationPreview, String> {
    let width = (clip.duration * 16.0).ceil().clamp(8.0, 512.0) as usize;
    let aim = aims(&clip.graph);
    let laser = clip.graph.laser().is_some();
    let mut frames = Vec::new();
    if let Some(annotation) = scene.annotations.first() {
        if (annotation.plan.primitive_ids.len()).saturating_mul(width) > 1_000_000 {
            return Err("clip preview exceeds one million head samples".into());
        }
        // A column per step for a heatmap. An aim's curves also need the
        // clip's last moment, and the solver's pan and tilt, which only the
        // composite gives; so do a laser clip's elements.
        let (count, scope) = if aim {
            (width + 1, crate::eval::Scope::Composite)
        } else if laser {
            (width, crate::eval::Scope::Composite)
        } else {
            (width, crate::eval::Scope::Single(0))
        };
        let times: Vec<_> = (0..count)
            .map(|index| {
                (span.0 + (span.1 - span.0) * index as f32 / width as f32).min(span.1.next_down())
            })
            .collect();
        frames = scene.try_render(&times, scope, &mut crate::eval::Arena::default())?;
    }
    // An aim gives no light: its picture is where the beams point, and on a
    // rig that can move, the pan and tilt that take them there.
    if aim {
        let mut preview =
            crate::annotation_preview::render_aim_preview(clip_id.to_owned(), &frames, cells);
        preview.aim = scene
            .rig()
            .and_then(|rig| crate::annotation_preview::aim_curves(&frames, cells, rig));
        return Ok(preview);
    }
    if laser {
        return Ok(crate::annotation_preview::render_laser_preview(
            clip_id.to_owned(),
            &frames,
        ));
    }
    let order = crate::annotation_preview::head_order(cells);
    Ok(crate::annotation_preview::render_preview(
        clip_id.to_owned(),
        &frames,
        Some(&order),
    ))
}

fn aims(graph: &luma_patterns::ClipGraph) -> bool {
    graph.output_kind() == Some(luma_patterns::clip_graph::Kind::Aim)
}

const STAND_IN_HEADS: usize = 16;
/// How far a stand-in head turns, pan then tilt, `[lo, hi]` degrees from
/// home: a common moving head's.
const STAND_IN_RANGE: [[f64; 2]; 2] = [[-270., 270.], [-135., 135.]];

/// It needs no
/// venue, track or score, so a preset browser always has a picture to show
/// before, or without, the real rig's.
pub fn stand_in_strip(
    graph: &luma_patterns::ClipGraph,
    beats: f64,
) -> Result<crate::models::patterns::AnnotationPreview, String> {
    let mut cells = line_cells(STAND_IN_HEADS);
    if let Some(heads) = graph.laser() {
        cells = line_cells(heads.count);
        for (i, cell) in cells.iter_mut().enumerate() {
            cell.id = format!("projector:{i}");
        }
    }
    // An aim reads against the room: the line hangs a metre up and a metre
    // upstage of center stage, so a point at the origin is in front of it.
    if aims(graph) {
        for cell in &mut cells {
            cell.uvz = [cell.uvz[0] - 0.5, -1., 1.];
            cell.world = [cell.uvz[0], 1., 1.];
        }
    }
    synthetic_strip(&stand_in_clip(graph, beats), &cells)
}

fn stand_in_clip(graph: &luma_patterns::ClipGraph, beats: f64) -> luma_patterns::Clip {
    luma_patterns::Clip {
        name: String::new(),
        label: None,
        start: 0.,
        duration: beats,
        seed: 0,
        selection: luma_patterns::Selection::all(),
        z_index: 0,
        blend_mode: luma_patterns::BlendMode::Replace,
        graph: graph.clone(),
    }
}

fn line_cells(heads: usize) -> Vec<luma_patterns::Cell> {
    (0..heads)
        .map(|i| {
            let u = i as f64 / (heads.max(2) - 1) as f64;
            luma_patterns::Cell {
                id: format!("head-{i:02}"),
                group: "row".into(),
                world: [u, 0., 2.],
                uvz: [u, 0., 1.],
                home: [0.0, 0.0, -1.0],
            }
        })
        .collect()
}

fn stand_in_rig(cells: &[luma_patterns::Cell]) -> crate::eval::aim::Rig {
    let mut rig = crate::eval::aim::Rig::default();
    for cell in cells {
        let mount = fixture_kinematics::Mount::from_frame(
            glam::DVec3::from(cell.world).as_vec3(),
            glam::Mat3::IDENTITY,
        );
        rig.insert(
            cell.id.clone(),
            crate::eval::aim::Head::with_travel(mount, STAND_IN_RANGE),
        );
    }
    rig
}

#[derive(Debug)]
pub(crate) struct BeatPulse;

impl luma_patterns::FeatureSource for BeatPulse {
    fn sample(
        &self,
        _request: &luma_patterns::FeatureRequest,
        beat: f64,
    ) -> luma_patterns::Result<f64> {
        Ok((1. - beat.rem_euclid(1.)).powi(2))
    }
    fn range(&self, _request: &luma_patterns::FeatureRequest) -> luma_patterns::Result<(f64, f64)> {
        Ok((0., 1.))
    }
}

/// Only the scene is made up: [`strip`] samples it as it does a real clip's.
fn synthetic_strip(
    clip: &luma_patterns::Clip,
    cells: &[luma_patterns::Cell],
) -> Result<crate::models::patterns::AnnotationPreview, String> {
    // 120 BPM: a beat every half second, far past any clip here.
    let beats = (clip.start + clip.duration).ceil() as usize + 64;
    let clock = luma_patterns::BeatTimeline::new((0..beats).map(|i| i as f64 * 0.5).collect(), 0.)
        .map_err(|error| error.to_string())?;
    let library = standard_library();
    let prepared = luma_patterns::PreparedGraph::new(
        &library,
        &clip.graph,
        luma_patterns::Frame {
            cells,
            features: None,
            beat: clip.start,
            clip_start: clip.start,
            clip_duration: clip.duration,
            seed: clip.seed,
        },
    )
    .map_err(|error| error.to_string())?;
    let prepared = if prepared.feature_requests().is_empty() {
        prepared
    } else {
        prepared
            .with_features(std::sync::Arc::new(BeatPulse))
            .map_err(|error| error.to_string())?
    };
    let plan = crate::eval::lighting::compile_clip(clip, clock, cells.to_vec(), prepared)
        .map_err(|error| error.to_string())?;
    let span = plan.span;
    let scene = crate::eval::Scene::new(vec![crate::eval::CompiledAnnotation {
        span,
        plan: std::sync::Arc::new(plan),
        z_index: 0,
        blend_mode: clip.blend_mode,
    }])
    .with_rig(stand_in_rig(cells))?;
    strip("clip", clip, &scene, span, cells)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The strip of `graph` over `heads` heads in a row along U, shuffled
    /// so selection order says nothing about where a head is.
    fn graph_strip(
        graph: serde_json::Value,
        heads: usize,
    ) -> crate::models::patterns::AnnotationPreview {
        let mut cells = line_cells(heads);
        cells.reverse();
        cells.swap(1, heads / 2);
        let graph: luma_patterns::ClipGraph = serde_json::from_value(graph).unwrap();
        synthetic_strip(&stand_in_clip(&graph, 4.0), &cells).unwrap()
    }

    #[test]
    fn every_shipped_preset_has_a_stand_in_strip() {
        for preset in &luma_patterns::presets().clips {
            let strip = stand_in_strip(&preset.graph, 8.0)
                .unwrap_or_else(|error| panic!("{}: {error}", preset.name));
            assert_eq!(strip.width, 128, "{}", preset.name);
        }
    }

    #[test]
    fn a_laser_clip_strip_is_its_beams_across_the_canvas() {
        let graph: luma_patterns::ClipGraph = serde_json::from_value(serde_json::json!({
            "version": 5,
            "nodes": {
                "laser1": {
                    "kind": "laser",
                    "settings": {"shape": "line", "draw": "beams"},
                    "inputs": {"count": 5, "size": 1},
                },
            },
        }))
        .unwrap();
        let strip = stand_in_strip(&graph, 4.0).unwrap();
        let lit = |col: u32| -> Vec<u32> {
            (0..strip.height)
                .filter(|row| strip.pixels[((row * strip.width + col) * 4) as usize] > 0)
                .collect()
        };
        let first = lit(0);
        assert_eq!(first.len(), 5, "{first:?}");
        assert_eq!((first[0], first[4]), (0, strip.height - 1));
        assert_eq!(lit(strip.width - 1), first);
    }

    fn brightest(preview: &crate::models::patterns::AnnotationPreview) -> Vec<Option<u32>> {
        (0..preview.width)
            .map(|col| {
                let at = |row: u32| {
                    let i = ((row * preview.width + col) * 4) as usize;
                    preview.pixels[i..i + 3]
                        .iter()
                        .map(|v| u32::from(*v))
                        .sum::<u32>()
                };
                (0..preview.height)
                    .max_by_key(|row| at(*row))
                    .filter(|row| at(*row) > 0)
            })
            .collect()
    }

    #[test]
    fn a_chase_strip_is_a_diagonal() {
        let preview = graph_strip(
            serde_json::json!({"version": 5, "nodes": {
                "space1": {"kind": "space", "settings": {"kind": "line", "wrap": "no"}},
                "curve1": {"kind": "curve", "settings": {"kind": "number"},
                           "inputs": {"x": {"node": "space1"},
                                      "shape": {"points": [[0, 1], [1, 0]]}, "low": 60, "high": 360}},
                "time1": {"kind": "time",
                          "inputs": {"every": 2, "phase": {"node": "curve1"}}},
                "mask1": {"kind": "mask", "inputs": {"x": {"node": "time1"}, "end": 0.1667}},
                "color1": {"kind": "color", "inputs": {"brightness": {"node": "mask1"}}}}}),
            48,
        );
        assert_eq!((preview.width, preview.height), (64, 32));
        let rows: Vec<u32> = brightest(&preview)[..32]
            .iter()
            .flatten()
            .copied()
            .collect();
        assert!(rows.len() > 16, "{rows:?}");
        assert!(rows.windows(2).all(|pair| pair[1] >= pair[0]), "{rows:?}");
        assert!(rows.last().unwrap() - rows[0] >= 24, "{rows:?}");
    }

    #[test]
    fn an_aim_strip_shows_where_the_beams_point_and_how_they_move() {
        let picture = |name: &str| {
            let preset = luma_patterns::presets().clip(name).unwrap();
            let strip = stand_in_strip(&preset.graph, 16.0).unwrap();
            assert_eq!((strip.width, strip.height), (128, 28), "{name}");
            strip.pixels
        };
        let moves = |pixels: &[u8]| pixels.chunks(4).any(|px| (60..120).contains(&px[0]));
        let still = picture("Position");
        assert!(!moves(&still));
        for name in ["Fan", "Converge", "Bloom"] {
            assert_ne!(picture(name), still, "{name}");
        }
        for name in [
            "Bloom", "Sweep", "Nod wave", "Circle", "Figure-8", "Ballyhoo",
        ] {
            assert!(moves(&picture(name)), "{name}");
        }
    }

    #[test]
    fn an_aim_stand_in_has_pan_and_tilt_curves() {
        let aim = |name: &str| {
            let preset = luma_patterns::presets().clip(name).unwrap();
            stand_in_strip(&preset.graph, 16.0)
                .unwrap()
                .aim
                .unwrap_or_else(|| panic!("{name} has no curves"))
        };
        let fan = aim("Fan");
        assert!(fan.pan.len() > 1, "{fan:?}");
        assert!(!fan.tilt.is_empty());
        let position = aim("Position");
        assert_eq!((position.pan.len(), position.tilt.len()), (1, 1));
        let wash = luma_patterns::presets().clip("Wash").unwrap();
        assert!(stand_in_strip(&wash.graph, 16.0).unwrap().aim.is_none());
    }

    #[test]
    fn a_gradient_strip_is_bands_constant_over_time() {
        let preview = graph_strip(
            serde_json::json!({"version": 5, "nodes": {
                "space1": {"kind": "space", "settings": {"kind": "line", "wrap": "no"}},
                "curve1": {"kind": "curve", "settings": {"kind": "color"},
                           "inputs": {"x": {"node": "space1"}, "gradient": {"stops": [
                               {"t": 0, "color": [1, 0, 1]}, {"t": 1, "color": [0, 0, 1]}]}}},
                "color1": {"kind": "color", "inputs": {"color": {"node": "curve1"}}}}}),
            48,
        );
        let pixel = |row: u32, col: u32| {
            let i = ((row * preview.width + col) * 4) as usize;
            preview.pixels[i..i + 3].to_vec()
        };
        for row in 0..preview.height {
            assert_eq!(pixel(row, 0), pixel(row, preview.width - 1), "row {row}");
        }
        // Magenta at one end of the rig, blue at the other. Rec. 2020 blue
        // leaves the display gamut, so it shows as the strongest channel.
        let (first, last) = (pixel(0, 0), pixel(preview.height - 1, 0));
        assert!(
            first[0] > 200 && last[2] > last[0] && last[2] > last[1],
            "{first:?} … {last:?}"
        );
    }
}
