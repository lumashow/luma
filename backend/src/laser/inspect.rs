//! Fast laser motion telemetry for agent verification and full-show review.
//!
//! Measures canvas bounds, active point counts, adjacent beam crossings,
//! pairwise beam motion correlation, single-frame jumps, left/right mirror
//! symmetry, scan rate (flicker risk), and unset-window status without running
//! the GPU renderer.

use std::collections::BTreeMap;

use luma_patterns::laser::Layer;
use serde::Serialize;

use super::{scan, LaserRig, FLICKER_RATE};
use crate::models::universe::UniverseState;

/// Per-projector laser motion summary over a sampled time window.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectorReport {
    pub id: String,
    pub point_count: usize,
    pub active_frames: usize,
    pub active_min: usize,
    pub active_max: usize,
    pub x_bounds: Option<[f64; 2]>,
    pub y_bounds: Option<[f64; 2]>,
    pub crossings: usize,
    pub motion_correlation: Option<f64>,
    pub max_step: f64,
    pub min_scan_hz: Option<f64>,
    pub flicker_frames: usize,
}

/// Whole-rig laser motion summary over a sampled time window.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LaserReport {
    pub window_set: bool,
    pub projectors: usize,
    pub active_frames: usize,
    pub total_frames: usize,
    pub min_scan_hz: Option<f64>,
    pub flicker_frames: usize,
    pub mirror_error: Option<f64>,
    pub per_projector: Vec<ProjectorReport>,
    pub warnings: Vec<String>,
}

fn is_lit(rgb: [f64; 3], intensity: f64) -> bool {
    intensity > 1e-4 && rgb.iter().any(|&c| c * intensity > 1e-4)
}

/// Measure laser motion and scanner health across `frames` sampled at `times`
/// (in seconds).
pub fn inspect(rig: &LaserRig, frames: &[UniverseState], times: &[f64]) -> LaserReport {
    let window = rig.window();
    let total_frames = frames.len();
    let mut active_frames = 0usize;
    let mut overall_min_hz: Option<f64> = None;
    let mut overall_flicker = 0usize;

    // Track per-projector metrics.
    let mut per_projector = Vec::with_capacity(rig.projectors.len());
    for projector in &rig.projectors {
        let mut point_count = 0usize;
        let mut proj_active_frames = 0usize;
        let mut active_min = usize::MAX;
        let mut active_max = 0usize;
        let mut x_min = f64::INFINITY;
        let mut x_max = f64::NEG_INFINITY;
        let mut y_min = f64::INFINITY;
        let mut y_max = f64::NEG_INFINITY;
        let mut crossings = 0usize;
        let mut max_step = 0.0_f64;
        let mut min_scan_hz: Option<f64> = None;
        let mut flicker_frames = 0usize;

        // Previous frame's layers keyed by layer id: vec of (lit, [x, y]).
        let mut prev_layers: BTreeMap<u32, Vec<(bool, [f64; 2])>> = BTreeMap::new();
        // Per-point velocity series on the first/primary layer id seen.
        let mut primary_layer: Option<u32> = None;
        let mut velocities: Vec<Vec<[f64; 2]>> = Vec::new();

        for (k, state) in frames.iter().enumerate() {
            let clock_s = times.get(k).copied().unwrap_or(k as f64 / 30.0);
            let solved = scan::frame(window, projector, state, clock_s);
            if let Some(ref frame) = solved {
                let hz = frame.scans();
                min_scan_hz = Some(min_scan_hz.map_or(hz, |m| m.min(hz)));
                if hz < FLICKER_RATE {
                    flicker_frames += 1;
                }
            }
            let gated_on = solved.is_some();

            let mut cur_layers: BTreeMap<u32, Vec<(bool, [f64; 2])>> = BTreeMap::new();
            let mut lit_here = 0usize;
            for layer in state
                .lasers
                .iter()
                .filter(|l| l.projector == projector.id && l.intensity > 0.)
            {
                point_count = point_count.max(layer.points.len());
                if primary_layer.is_none() && !layer.points.is_empty() {
                    primary_layer = Some(layer.layer);
                }
                let mut pts = Vec::with_capacity(layer.points.len());
                for pt in &layer.points {
                    let lit = gated_on && is_lit(pt.rgb, layer.intensity);
                    if lit {
                        lit_here += 1;
                        x_min = x_min.min(pt.at[0]);
                        x_max = x_max.max(pt.at[0]);
                        y_min = y_min.min(pt.at[1]);
                        y_max = y_max.max(pt.at[1]);
                    }
                    pts.push((lit, pt.at));
                }
                cur_layers.insert(layer.layer, pts);
            }

            if lit_here > 0 {
                proj_active_frames += 1;
                active_min = active_min.min(lit_here);
                active_max = active_max.max(lit_here);
            }

            // Consecutive-frame motion metrics.
            for (&layer_id, cur) in &cur_layers {
                let Some(prev) = prev_layers.get(&layer_id) else {
                    continue;
                };
                if prev.len() != cur.len() {
                    continue;
                }
                // Single-frame step distance.
                for i in 0..cur.len() {
                    if prev[i].0 && cur[i].0 {
                        let step = (cur[i].1[0] - prev[i].1[0]).hypot(cur[i].1[1] - prev[i].1[1]);
                        max_step = max_step.max(step);
                    }
                }
                // Adjacent beam crossings (x order swap).
                for i in 0..cur.len().saturating_sub(1) {
                    if prev[i].0 && prev[i + 1].0 && cur[i].0 && cur[i + 1].0 {
                        let d_prev = prev[i + 1].1[0] - prev[i].1[0];
                        let d_cur = cur[i + 1].1[0] - cur[i].1[0];
                        if d_prev * d_cur < -1e-9 {
                            crossings += 1;
                        }
                    }
                }
                // Record velocities on the primary layer for motion correlation.
                if Some(layer_id) == primary_layer {
                    if velocities.len() < cur.len() {
                        velocities.resize_with(cur.len(), Vec::new);
                    }
                    for i in 0..cur.len() {
                        if prev[i].0 && cur[i].0 {
                            velocities[i]
                                .push([cur[i].1[0] - prev[i].1[0], cur[i].1[1] - prev[i].1[1]]);
                        }
                    }
                }
            }
            prev_layers = cur_layers;
        }

        if let Some(hz) = min_scan_hz {
            overall_min_hz = Some(overall_min_hz.map_or(hz, |m| m.min(hz)));
        }
        overall_flicker = overall_flicker.max(flicker_frames);

        per_projector.push(ProjectorReport {
            id: projector.id.clone(),
            point_count,
            active_frames: proj_active_frames,
            active_min: if proj_active_frames > 0 {
                active_min
            } else {
                0
            },
            active_max,
            x_bounds: (x_min <= x_max).then_some([x_min, x_max]),
            y_bounds: (y_min <= y_max).then_some([y_min, y_max]),
            crossings,
            motion_correlation: mean_pairwise_correlation(&velocities),
            max_step,
            min_scan_hz,
            flicker_frames,
        });
    }

    for (k, state) in frames.iter().enumerate() {
        let clock_s = times.get(k).copied().unwrap_or(k as f64 / 30.0);
        if rig
            .projectors
            .iter()
            .any(|p| scan::frame(window, p, state, clock_s).is_some())
        {
            active_frames += 1;
        }
    }

    let mirror_error = mirror_symmetry_error(rig, frames);

    let mut warnings = Vec::new();
    if rig.window.is_none() && active_frames > 0 {
        warnings.push(
            "laser window is not set on this venue; clips are using the default window".into(),
        );
    }
    if overall_flicker > 0 {
        if let Some(hz) = overall_min_hz {
            warnings.push(format!(
                "laser scan rate dropped to {hz:.1} Hz (below {FLICKKER:.0} Hz flicker threshold) on {overall_flicker} frame(s)",
                FLICKKER = FLICKER_RATE,
            ));
        }
    }
    let worst_step = per_projector
        .iter()
        .map(|p| p.max_step)
        .fold(0.0_f64, f64::max);
    if worst_step > 0.45 {
        warnings.push(format!(
            "laser beam jumped {worst_step:.2} canvas units in a single frame"
        ));
    }
    if active_frames == 0 && !rig.projectors.is_empty() {
        warnings.push("no laser output in this window".into());
    }

    LaserReport {
        window_set: rig.window.is_some(),
        projectors: rig.projectors.len(),
        active_frames,
        total_frames,
        min_scan_hz: overall_min_hz,
        flicker_frames: overall_flicker,
        mirror_error,
        per_projector,
        warnings,
    }
}

/// Mean pairwise Pearson correlation of per-point motion across consecutive
/// frames (`~1.0` = rigid block motion, `~0.0` = independent per-beam motion).
fn mean_pairwise_correlation(velocities: &[Vec<[f64; 2]>]) -> Option<f64> {
    let n = velocities.len();
    if n < 2 {
        return None;
    }
    // Flatten [dx, dy] per step for each moving point.
    let series: Vec<Vec<f64>> = velocities
        .iter()
        .filter(|v| v.len() >= 3)
        .map(|v| v.iter().flat_map(|&[dx, dy]| [dx, dy]).collect())
        .collect();
    if series.len() < 2 {
        return None;
    }
    let mut sum = 0.0;
    let mut count = 0usize;
    for i in 0..series.len() {
        for j in (i + 1)..series.len() {
            let len = series[i].len().min(series[j].len());
            if len < 6 {
                continue;
            }
            if let Some(r) = pearson(&series[i][..len], &series[j][..len]) {
                sum += r;
                count += 1;
            }
        }
    }
    (count > 0).then(|| sum / count as f64)
}

fn pearson(a: &[f64], b: &[f64]) -> Option<f64> {
    let n = a.len() as f64;
    let ma = a.iter().sum::<f64>() / n;
    let mb = b.iter().sum::<f64>() / n;
    let mut cov = 0.0;
    let mut va = 0.0;
    let mut vb = 0.0;
    for (&x, &y) in a.iter().zip(b) {
        let da = x - ma;
        let db = y - mb;
        cov += da * db;
        va += da * da;
        vb += db * db;
    }
    let denom = (va * vb).sqrt();
    (denom > 1e-12).then(|| (cov / denom).clamp(-1.0, 1.0))
}

/// Max mirror symmetry discrepancy `max(|x_L + x_R|, |y_L - y_R|)` across
/// symmetric left/right projector pairs.
fn mirror_symmetry_error(rig: &LaserRig, frames: &[UniverseState]) -> Option<f64> {
    let mut pairs = Vec::new();
    for left in rig.projectors.iter().filter(|p| p.basis.origin.x < -0.1) {
        let right = rig
            .projectors
            .iter()
            .filter(|p| p.basis.origin.x > 0.1)
            .find(|r| {
                (left.basis.origin.x + r.basis.origin.x).abs() < 0.5
                    && (left.basis.origin.y - r.basis.origin.y).abs() < 0.5
                    && (left.basis.origin.z - r.basis.origin.z).abs() < 0.5
            });
        if let Some(right) = right {
            pairs.push((left.id.as_str(), right.id.as_str()));
        }
    }
    if pairs.is_empty() {
        return None;
    }
    let mut max_err: Option<f64> = None;
    for state in frames {
        for &(left_id, right_id) in &pairs {
            let left_layers: Vec<&Layer> = state
                .lasers
                .iter()
                .filter(|l| l.projector == left_id && l.intensity > 0.)
                .collect();
            let right_layers: Vec<&Layer> = state
                .lasers
                .iter()
                .filter(|l| l.projector == right_id && l.intensity > 0.)
                .collect();
            for ll in &left_layers {
                let Some(rl) = right_layers
                    .iter()
                    .find(|rl| rl.layer == ll.layer && rl.points.len() == ll.points.len())
                else {
                    continue;
                };
                let n = ll.points.len();
                if n == 0 {
                    continue;
                }
                let err_for = |rev: bool| -> f64 {
                    (0..n)
                        .map(|i| {
                            let j = if rev { n - 1 - i } else { i };
                            let a = ll.points[i].at;
                            let b = rl.points[j].at;
                            (a[0] + b[0]).abs().max((a[1] - b[1]).abs())
                        })
                        .fold(0.0_f64, f64::max)
                };
                let err = err_for(false).min(err_for(true));
                max_err = Some(max_err.map_or(err, |m| m.max(err)));
            }
        }
    }
    max_err
}

#[cfg(test)]
mod tests {
    use super::super::tests::facing_house;
    use super::*;
    use luma_patterns::laser::{Draw, Point};

    #[test]
    fn rigid_vs_independent_motion_correlation() {
        let rig = LaserRig {
            projectors: vec![facing_house("p", 0.)],
            window: Some(super::super::Window {
                turn: [-20., 20.],
                tilt: [5., 25.],
            }),
            shared: Default::default(),
        };
        // Rigid sweep: all 4 beams shift by the same dx each frame.
        let rigid_frames: Vec<UniverseState> = (0..12)
            .map(|k| {
                let shift = (k as f64 * 0.5).sin() * 0.3;
                UniverseState {
                    lasers: vec![Layer {
                        projector: "p".into(),
                        layer: 0,
                        draw: Draw::Beams,
                        points: (0..4)
                            .map(|i| Point {
                                at: [-0.6 + i as f64 * 0.4 + shift, 0.],
                                rgb: [1.; 3],
                            })
                            .collect(),
                        intensity: 1.,
                    }],
                    ..Default::default()
                }
            })
            .collect();
        let times: Vec<f64> = (0..12).map(|k| k as f64 * 0.05).collect();
        let report = inspect(&rig, &rigid_frames, &times);
        assert!(report.window_set);
        assert_eq!(report.active_frames, 12);
        let corr = report.per_projector[0].motion_correlation.unwrap();
        assert!(corr > 0.99, "rigid sweep should correlate ~1.0, got {corr}");
        assert_eq!(report.per_projector[0].crossings, 0);

        // Independent motion: beams oscillate at orthogonal frequencies.
        let indep_frames: Vec<UniverseState> = (0..32)
            .map(|k| {
                let t = k as f64 * 0.25;
                UniverseState {
                    lasers: vec![Layer {
                        projector: "p".into(),
                        layer: 0,
                        draw: Draw::Beams,
                        points: (0..4)
                            .map(|i| {
                                let freq = (i + 1) as f64;
                                Point {
                                    at: [-0.6 + i as f64 * 0.4, (t * freq).sin() * 0.3],
                                    rgb: [1.; 3],
                                }
                            })
                            .collect(),
                        intensity: 1.,
                    }],
                    ..Default::default()
                }
            })
            .collect();
        let times32: Vec<f64> = (0..32).map(|k| k as f64 * 0.05).collect();
        let indep_report = inspect(&rig, &indep_frames, &times32);
        let indep_corr = indep_report.per_projector[0].motion_correlation.unwrap();
        assert!(
            indep_corr.abs() < 0.25,
            "independent motion should have low correlation, got {indep_corr}"
        );
    }

    #[test]
    fn mirror_symmetry_and_unset_window_warning() {
        let rig = LaserRig {
            projectors: vec![facing_house("left", -3.), facing_house("right", 3.)],
            window: None,
            shared: Default::default(),
        };
        let frame = UniverseState {
            lasers: vec![
                Layer {
                    projector: "left".into(),
                    layer: 0,
                    draw: Draw::Beams,
                    points: vec![
                        Point {
                            at: [-0.5, 0.2],
                            rgb: [1.; 3],
                        },
                        Point {
                            at: [0.1, -0.3],
                            rgb: [1.; 3],
                        },
                    ],
                    intensity: 1.,
                },
                Layer {
                    projector: "right".into(),
                    layer: 0,
                    draw: Draw::Beams,
                    points: vec![
                        Point {
                            at: [0.5, 0.2],
                            rgb: [1.; 3],
                        },
                        Point {
                            at: [-0.1, -0.3],
                            rgb: [1.; 3],
                        },
                    ],
                    intensity: 1.,
                },
            ],
            ..Default::default()
        };
        let report = inspect(&rig, &[frame], &[0.0]);
        assert!(!report.window_set);
        assert!(report.mirror_error.unwrap() < 1e-9);
        assert!(report
            .warnings
            .iter()
            .any(|w| w.contains("laser window is not set")));
    }
}
