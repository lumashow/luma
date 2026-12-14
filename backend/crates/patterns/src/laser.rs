//! Canvas coordinates run from −1 to 1 across and up
//! the venue's window; a solver turns them into directions and galvo angles.
use crate::runtime::EvaluatedValue;
use crate::{Error, Result};
use serde::{Deserialize, Serialize};

pub const OUTPUT: &str = "laser_points";
pub const POINT_CHANNELS: usize = 6;
pub const DEFAULT_COUNT: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Shape {
    Line,
    Ring,
    Grid,
}

impl Shape {
    pub fn from_setting(setting: Option<&str>) -> Self {
        match setting {
            Some("ring") => Shape::Ring,
            Some("grid") => Shape::Grid,
            _ => Shape::Line,
        }
    }

    pub fn code(self) -> f64 {
        match self {
            Shape::Line => 0.,
            Shape::Ring => 1.,
            Shape::Grid => 2.,
        }
    }

    pub fn from_code(code: f64) -> Self {
        match code as u8 {
            1 => Shape::Ring,
            2 => Shape::Grid,
            _ => Shape::Line,
        }
    }

    pub fn unit(self, index: usize, count: usize) -> [f64; 2] {
        let spread = |i: usize, n: usize| {
            if n > 1 {
                2. * i as f64 / (n - 1) as f64 - 1.
            } else {
                0.
            }
        };
        match self {
            Shape::Line => [spread(index, count), 0.],
            Shape::Ring => {
                let n = count.max(1) as f64;
                let turn = std::f64::consts::TAU * (index as f64 / n);
                [turn.sin(), turn.cos()]
            }
            Shape::Grid => {
                let columns = (count as f64).sqrt().ceil().max(1.) as usize;
                let rows = count.div_ceil(columns);
                [
                    spread(index % columns, columns),
                    -spread(index / columns, rows),
                ]
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Draw {
    /// Discrete beams: the scanner dwells on each lit point and blanks between.
    Beams,
    /// Open polyline: lit strokes connect consecutive points `0 → n-1`.
    Line,
    /// Closed polyline: lit strokes connect `0 → n-1 → 0`.
    Loop,
}

impl Draw {
    pub fn from_setting(setting: Option<&str>) -> Self {
        match setting {
            Some("line") => Draw::Line,
            Some("loop") => Draw::Loop,
            _ => Draw::Beams,
        }
    }
}

pub fn frame(size: f64, rotation: f64) -> [[f64; 2]; 2] {
    let (sin, cos) = rotation.to_radians().sin_cos();
    [[size * cos, size * sin], [-size * sin, size * cos]]
}

pub fn apply(frame: [[f64; 2]; 2], [u, v]: [f64; 2]) -> [f64; 2] {
    [
        frame[0][0] * u + frame[0][1] * v,
        frame[1][0] * u + frame[1][1] * v,
    ]
}

/// `rgb` is already scaled by brightness.
/// Black is the light off (blanked).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Point {
    pub at: [f64; 2],
    pub rgb: [f64; 3],
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Layer {
    pub projector: String,
    pub layer: u32,
    pub draw: Draw,
    /// Points in order along the clip's shape.
    pub points: Vec<Point>,
    /// How much of the layer shows, 0 to 1 (its clip alpha / level).
    pub intensity: f64,
}

impl Layer {
    pub fn read(
        value: &EvaluatedValue,
        ids: &[String],
        times: usize,
    ) -> Result<Vec<Vec<(f64, Point)>>> {
        let signal = value
            .signal()
            .filter(|signal| signal.values().dim().2 == POINT_CHANNELS)
            .ok_or_else(|| Error("a laser graph gives alpha, x, y and rgb per point".into()))?;
        let rows = ids
            .iter()
            .map(|id| match signal.fixtures() {
                None => Ok(0),
                Some(points) => points
                    .iter()
                    .position(|point| point == id)
                    .ok_or_else(|| Error(format!("the laser output is missing point {id}"))),
            })
            .collect::<Result<Vec<_>>>()?;
        Ok((0..times)
            .map(|t| {
                rows.iter()
                    .map(|&n| {
                        let v = |ch: usize| signal.at(n, t, ch);
                        (
                            v(0),
                            Point {
                                at: [v(1), v(2)],
                                rgb: [v(3), v(4), v(5)],
                            },
                        )
                    })
                    .collect()
            })
            .collect())
    }

    pub fn position_at(&self, s: f64) -> [f64; 2] {
        let n = self.points.len();
        if n == 0 {
            return [0., 0.];
        }
        if n == 1 {
            return self.points[0].at;
        }
        let at = s.clamp(0., 1.) * (n - 1) as f64;
        let below = (at.floor() as usize).min(n - 2);
        let frac = at - below as f64;
        let (a, b) = (self.points[below].at, self.points[below + 1].at);
        [a[0] + (b[0] - a[0]) * frac, a[1] + (b[1] - a[1]) * frac]
    }
}

pub fn order(index: usize, count: usize) -> f64 {
    if count > 1 {
        index as f64 / (count - 1) as f64
    } else {
        0.5
    }
}

pub fn add(under: &mut Vec<Layer>, top: Vec<Layer>) {
    under.extend(top);
}

pub fn replace(under: &mut Vec<Layer>, mut top: Vec<Layer>) {
    let mut projectors: Vec<String> = Vec::new();
    for layer in &top {
        if !projectors.contains(&layer.projector) {
            projectors.push(layer.projector.clone());
        }
    }
    for projector in &projectors {
        let on = |l: &&Layer| l.projector == *projector;
        let under_ref = under.iter().rev().find(|l| on(l)).cloned();
        let top_ref = top.iter().rev().find(|l| on(l)).cloned();
        let Some(top_ref) = top_ref else {
            continue;
        };
        let alpha = top_ref.intensity.clamp(0., 1.);
        for layer in under.iter_mut().filter(|l| on(&&**l)) {
            let n = layer.points.len();
            for (i, point) in layer.points.iter_mut().enumerate() {
                let target = top_ref.position_at(order(i, n));
                point.at = [
                    point.at[0] + (target[0] - point.at[0]) * alpha,
                    point.at[1] + (target[1] - point.at[1]) * alpha,
                ];
            }
            layer.intensity *= 1. - alpha;
        }
        if let Some(below) = under_ref {
            for layer in top.iter_mut().filter(|l| on(&&**l)) {
                let a = layer.intensity.clamp(0., 1.);
                let n = layer.points.len();
                for (i, point) in layer.points.iter_mut().enumerate() {
                    let from = below.position_at(order(i, n));
                    point.at = [
                        from[0] + (point.at[0] - from[0]) * a,
                        from[1] + (point.at[1] - from[1]) * a,
                    ];
                }
            }
        }
    }
    under.retain(|layer| layer.intensity > 0.);
    under.extend(top);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layer(layer: u32, xs: &[f64], rgb: [f64; 3], intensity: f64) -> Layer {
        Layer {
            projector: "p".into(),
            layer,
            draw: Draw::Beams,
            points: xs.iter().map(|&x| Point { at: [x, 0.], rgb }).collect(),
            intensity,
        }
    }

    #[test]
    fn line_spans_canvas_and_lone_point_sits_at_center() {
        assert_eq!(Shape::Line.unit(0, 5), [-1., 0.]);
        assert_eq!(Shape::Line.unit(4, 5), [1., 0.]);
        assert_eq!(Shape::Line.unit(0, 1), [0., 0.]);
        assert_eq!(order(0, 1), 0.5);
        assert_eq!(order(3, 4), 1.);
    }

    #[test]
    fn ring_stays_on_unit_circle_from_top_clockwise() {
        let top = Shape::Ring.unit(0, 4);
        let right = Shape::Ring.unit(1, 4);
        assert!(top[0].abs() < 1e-12 && (top[1] - 1.).abs() < 1e-12);
        assert!((right[0] - 1.).abs() < 1e-12 && right[1].abs() < 1e-12);
        for k in 0..12 {
            let [u, v] = Shape::Ring.unit(k, 12);
            assert!((u.hypot(v) - 1.).abs() < 1e-12);
        }
    }

    #[test]
    fn grid_is_as_square_as_count_allows() {
        let places: Vec<[f64; 2]> = (0..9).map(|i| Shape::Grid.unit(i, 9)).collect();
        assert_eq!(places[0], [-1., 1.]);
        assert_eq!(places[4], [0., 0.]);
        assert_eq!(places[8], [1., -1.]);
    }

    #[test]
    fn rotation_turns_clockwise() {
        let [x, y] = apply(frame(1., 90.), [1., 0.]);
        assert!(x.abs() < 1e-12 && (y + 1.).abs() < 1e-12, "{x} {y}");
    }

    #[test]
    fn add_draws_both_layers() {
        let mut under = vec![layer(0, &[0.], [1., 1., 1.], 1.)];
        add(&mut under, vec![layer(1, &[0.5], [1., 0., 0.], 0.5)]);
        assert_eq!(under.len(), 2);
    }

    #[test]
    fn replace_morphs_positions_and_keeps_colours_separate() {
        let mut out = vec![layer(0, &[-1., -1., -1.], [1., 0., 0.], 1.)];
        replace(&mut out, vec![layer(1, &[1., 1., 1.], [0., 0., 1.], 0.5)]);
        assert_eq!(out.len(), 2);
        for l in &out {
            for p in &l.points {
                assert!(p.at[0].abs() < 1e-12, "{p:?}");
            }
        }
        assert_eq!(out[0].points[0].rgb, [1., 0., 0.]);
        assert_eq!(out[1].points[0].rgb, [0., 0., 1.]);
        assert!((out[0].intensity + out[1].intensity - 1.).abs() < 1e-12);
    }

    #[test]
    fn replace_at_full_alpha_leaves_only_top() {
        let mut out = vec![layer(0, &[-1., -0.5], [1., 0., 0.], 1.)];
        replace(&mut out, vec![layer(1, &[1.], [0., 0., 1.], 1.)]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].points[0].at[0], 1.);
    }

    #[test]
    fn replace_leaves_other_projectors_alone() {
        let mut other = layer(0, &[-1.], [1., 1., 1.], 1.);
        other.projector = "q".into();
        let mut out = vec![other.clone()];
        replace(&mut out, vec![layer(1, &[1.], [0., 0., 1.], 1.)]);
        assert!(out.contains(&other));
    }
}
