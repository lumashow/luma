//! Directions in the room: U stage right, V downstage, Z up. A score never
//! holds pan or tilt; a solver turns aims into pan and tilt.
use crate::runtime::EvaluatedValue;
use crate::{Error, Result};
use serde::{Deserialize, Serialize};

const UP: [f64; 3] = [0.0, 0.0, 1.0];
pub const DOWN: [f64; 3] = [0.0, 0.0, -1.0];

/// `weight` is how much of the aim
/// the clips set; the rest is the head's home. The solver aims the head at
/// `slerp(home, direction, weight)`. Weight 1 is fully set by clips; weight
/// 0 is no aim.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Aim {
    /// A unit vector in U, V, Z.
    pub direction: [f64; 3],
    /// 0 to 1.
    pub weight: f64,
}

pub fn blend_aim(under: Option<Aim>, top: Aim) -> Option<Aim> {
    let alpha = top.weight.clamp(0.0, 1.0);
    if alpha <= 0.0 {
        return under;
    }
    let Some(under) = under.filter(|aim| aim.weight > 0.0) else {
        return Some(Aim {
            direction: top.direction,
            weight: alpha,
        });
    };
    let below = under.weight.clamp(0.0, 1.0);
    let weight = below + (1.0 - below) * alpha;
    Some(Aim {
        direction: slerp(under.direction, top.direction, alpha / weight),
        weight,
    })
}

pub const TURN_OUTPUT: &str = "turn";

pub const TURN_CHANNELS: usize = 12;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Turn {
    /// The way the spread leans the head, out from its rig's centre, its
    /// length the degrees.
    pub spread: [f64; 3],
    /// The way the twist leans the head, around its rig's centre, its
    /// length the degrees. A head beyond a mirror already twists the
    /// mirror image.
    pub twist: [f64; 3],
    /// Degrees counter-clockwise seen from above: toward the left of the
    /// aim, by the right-hand rule about +Z.
    pub yaw: f64,
    /// Degrees toward the up of the aim.
    pub pitch: f64,
    /// The mirror plane's normal, for a head on its low side.
    pub mirror: Option<[f64; 3]>,
    /// 0 to 1.
    pub alpha: f64,
}

impl Turn {
    #[must_use]
    pub fn from_channels(ch: [f64; TURN_CHANNELS]) -> Self {
        let mirror = [ch[8], ch[9], ch[10]];
        Self {
            spread: [ch[0], ch[1], ch[2]],
            twist: [ch[3], ch[4], ch[5]],
            yaw: ch[6],
            pitch: ch[7],
            mirror: (dot(mirror, mirror) > 1e-18).then_some(mirror),
            alpha: ch[11].clamp(0.0, 1.0),
        }
    }

    #[must_use]
    pub fn channels(&self) -> [f64; TURN_CHANNELS] {
        let [su, sv, sz] = self.spread;
        let [tu, tv, tz] = self.twist;
        let [mu, mv, mz] = self.mirror.unwrap_or([0.0; 3]);
        [
            su, sv, sz, tu, tv, tz, self.yaw, self.pitch, mu, mv, mz, self.alpha,
        ]
    }

    pub fn read(
        value: &EvaluatedValue,
        fixtures: &[String],
        times: usize,
    ) -> Result<Vec<Vec<Self>>> {
        let signal = value
            .signal()
            .filter(|signal| signal.values().dim().2 == TURN_CHANNELS)
            .ok_or_else(|| Error(format!("an aim turn needs {TURN_CHANNELS} channels")))?;
        let rows = fixtures
            .iter()
            .map(|id| match signal.fixtures() {
                None => Ok(0),
                Some(heads) => heads
                    .iter()
                    .position(|head| head == id)
                    .ok_or_else(|| Error(format!("the aim turn is missing head {id}"))),
            })
            .collect::<Result<Vec<_>>>()?;
        Ok((0..times)
            .map(|t| {
                rows.iter()
                    .map(|&n| Self::from_channels(std::array::from_fn(|ch| signal.at(n, t, ch))))
                    .collect()
            })
            .collect())
    }

    fn apply(&self, d: [f64; 3], scale: f64) -> [f64; 3] {
        let degrees = |v: [f64; 3]| dot(v, v).sqrt() * scale;
        let spread = lean(d, self.spread, degrees(self.spread));
        let shaped = lean(spread, self.twist, degrees(self.twist));
        mirrored_offset(shaped, self.yaw * scale, self.pitch * scale, self.mirror)
    }
}

#[must_use]
pub fn offset_aim(under: Option<Aim>, home: [f64; 3], turn: &Turn) -> Option<Aim> {
    let alpha = turn.alpha.clamp(0.0, 1.0);
    if alpha <= 0.0 {
        return under;
    }
    let (from, below) = match under.filter(|aim| aim.weight > 0.0) {
        Some(aim) => (aim.direction, aim.weight.clamp(0.0, 1.0)),
        None => (home, 0.0),
    };
    Some(Aim {
        direction: turn.apply(from, alpha),
        weight: below + (1.0 - below) * alpha,
    })
}

pub fn slerp(a: [f64; 3], b: [f64; 3], t: f64) -> [f64; 3] {
    let (a, b) = (unit(a), unit(b));
    let cos = dot(a, b).clamp(-1.0, 1.0);
    if cos > 1.0 - 1e-12 {
        return unit(std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t));
    }
    let (toward, angle) = if cos < -1.0 + 1e-12 {
        (frame(a).1, std::f64::consts::PI)
    } else {
        let across: [f64; 3] = std::array::from_fn(|i| b[i] - cos * a[i]);
        (unit(across), cos.acos())
    };
    let (sin, cos) = (angle * t).sin_cos();
    unit(std::array::from_fn(|i| a[i] * cos + toward[i] * sin))
}

pub fn frame(d: [f64; 3]) -> ([f64; 3], [f64; 3]) {
    let d = unit(d);
    let across = cross(d, UP);
    let right = if dot(across, across) < 1e-18 {
        [1.0, 0.0, 0.0]
    } else {
        unit(across)
    };
    (right, cross(right, d))
}

/// Turn `d` by `yaw` degrees toward the frame's left (counter-clockwise
/// seen from above, the right-hand rule about +Z, as the venue turns) and
/// `pitch` degrees toward its up.
pub fn offset(d: [f64; 3], yaw: f64, pitch: f64) -> [f64; 3] {
    let d = unit(d);
    let (right, up) = frame(d);
    let (sy, cy) = yaw.to_radians().sin_cos();
    let (sp, cp) = pitch.to_radians().sin_cos();
    unit(std::array::from_fn(|i| {
        cp * (cy * d[i] - sy * right[i]) + sp * up[i]
    }))
}

pub fn turned(f: [f64; 3], d: [f64; 3], yaw: f64, pitch: f64) -> [f64; 3] {
    let f = unit(f);
    let (right, up) = frame(f);
    let left = right.map(|v| -v);
    let (along, across, above) = (dot(d, f), dot(d, left), dot(d, up));
    let (sy, cy) = yaw.to_radians().sin_cos();
    let (sp, cp) = pitch.to_radians().sin_cos();
    let yawed: [f64; 3] = std::array::from_fn(|i| cy * f[i] + sy * left[i]);
    let left: [f64; 3] = std::array::from_fn(|i| cy * left[i] - sy * f[i]);
    let ahead: [f64; 3] = std::array::from_fn(|i| cp * yawed[i] + sp * up[i]);
    let up: [f64; 3] = std::array::from_fn(|i| cp * up[i] - sp * yawed[i]);
    unit(std::array::from_fn(|i| {
        along * ahead[i] + across * left[i] + above * up[i]
    }))
}

/// `mirror` is a unit normal.
pub fn mirrored_offset(d: [f64; 3], yaw: f64, pitch: f64, mirror: Option<[f64; 3]>) -> [f64; 3] {
    match mirror {
        Some(normal) => reflect(offset(reflect(d, normal), yaw, pitch), normal),
        None => offset(d, yaw, pitch),
    }
}

pub fn lean(d: [f64; 3], toward: [f64; 3], degrees: f64) -> [f64; 3] {
    let d = unit(d);
    let along = dot(toward, d);
    let across: [f64; 3] = std::array::from_fn(|i| toward[i] - along * d[i]);
    if dot(across, across) < 1e-18 || degrees == 0.0 {
        return d;
    }
    let across = unit(across);
    let (sin, cos) = degrees.to_radians().sin_cos();
    unit(std::array::from_fn(|i| cos * d[i] + sin * across[i]))
}

/// `n` is a unit normal.
pub fn reflect(v: [f64; 3], n: [f64; 3]) -> [f64; 3] {
    let along = dot(v, n);
    std::array::from_fn(|i| v[i] - 2.0 * along * n[i])
}

pub fn unit(v: [f64; 3]) -> [f64; 3] {
    let length = dot(v, v).sqrt();
    if length < 1e-12 || !length.is_finite() {
        DOWN
    } else {
        v.map(|x| x / length)
    }
}

pub(crate) fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
pub(crate) fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: [f64; 3], b: [f64; 3]) -> bool {
        a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-9)
    }

    #[test]
    fn slerp_follows_the_shortest_arc() {
        let half = slerp([1.0, 0.0, 0.0], [0.0, 1.0, 0.0], 0.5);
        let s = 0.5_f64.sqrt();
        assert!(close(half, [s, s, 0.0]), "{half:?}");
        assert!(close(slerp(DOWN, [0.0, 1.0, 0.0], 0.0), DOWN));
        assert!(close(slerp(DOWN, [0.0, 1.0, 0.0], 1.0), [0.0, 1.0, 0.0]));
    }

    #[test]
    fn positive_yaw_turns_counter_clockwise_seen_from_above() {
        assert!(close(offset([0.0, 1.0, 0.0], 90.0, 0.0), [-1.0, 0.0, 0.0]));
        assert!(offset([0.0, 0.766, -0.643], 30.0, 0.0)[0] < 0.0);
    }

    #[test]
    fn a_shape_turns_whole() {
        let f = [0.0, 0.766, -0.643];
        for (yaw, pitch) in [(0.0, 0.0), (30.0, 0.0), (0.0, -20.0), (140.0, 35.0)] {
            assert!(close(turned(f, f, yaw, pitch), offset(f, yaw, pitch)));
        }
        let (a, b) = (
            lean(f, [1.0, 0.0, 0.0], 25.0),
            lean(f, [0.0, 0.0, 1.0], 40.0),
        );
        let (ta, tb) = (turned(f, a, 50.0, -15.0), turned(f, b, 50.0, -15.0));
        assert!((dot(a, b) - dot(ta, tb)).abs() < 1e-9);
        assert!((dot(a, unit(f)) - dot(ta, offset(f, 50.0, -15.0))).abs() < 1e-9);
    }

    #[test]
    fn an_offset_spreads_the_aim_under_it() {
        let under = Aim {
            direction: [0.0, 1.0, 0.0],
            weight: 1.0,
        };
        let turn = |alpha| Turn {
            spread: [20.0, 0.0, 0.0],
            twist: [0.0; 3],
            yaw: 0.0,
            pitch: 0.0,
            mirror: None,
            alpha,
        };
        let full = offset_aim(Some(under), DOWN, &turn(1.0)).unwrap().direction;
        assert!(close(full, lean(under.direction, [1.0, 0.0, 0.0], 20.0)));
        let half = offset_aim(Some(under), DOWN, &turn(0.5)).unwrap().direction;
        assert!(close(half, lean(under.direction, [1.0, 0.0, 0.0], 10.0)));
    }

    #[test]
    fn a_turn_keeps_its_channels() {
        let turn = Turn {
            spread: [10.0, 0.0, 0.0],
            twist: [0.0, 5.0, 0.0],
            yaw: 20.0,
            pitch: -8.0,
            mirror: Some([1.0, 0.0, 0.0]),
            alpha: 0.5,
        };
        assert_eq!(Turn::from_channels(turn.channels()), turn);
    }

    #[test]
    fn blending_over_a_full_aim_is_slerp() {
        let under = Aim {
            direction: [1.0, 0.0, 0.0],
            weight: 1.0,
        };
        let top = Aim {
            direction: [0.0, 1.0, 0.0],
            weight: 0.25,
        };
        let blended = blend_aim(Some(under), top).unwrap();
        assert_eq!(blended.weight, 1.0);
        assert!(close(
            blended.direction,
            slerp(under.direction, top.direction, 0.25)
        ));
        assert_eq!(blend_aim(None, top).unwrap().weight, 0.25);
        let absent = Aim { weight: 0.0, ..top };
        assert_eq!(blend_aim(Some(under), absent), Some(under));
        assert_eq!(blend_aim(None, absent), None);
    }
}
