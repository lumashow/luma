mod view;

pub use view::{CurveStrip, StripView, plot};

use crate::gradient::{Gradient, GradientStop, Light};
use crate::preset_picker::Thumb;
use luma_patterns::{Ease, Envelope};

#[derive(Clone, Debug, PartialEq)]
pub enum StripValue {
    /// Its ends stay at x 0 and 1.
    Number(Envelope),
    Gradient(Gradient),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Clock {
    /// Beats the strip spans from x 0 to x 1.
    pub beats: f64,
    /// 0–1, while the track time is inside the span.
    pub phase: Option<f64>,
    pub playing: bool,
}

const MAX_STOPS: usize = 64;
const MAX_POINTS: usize = 256;
pub(crate) const PLOT_H: f32 = 96.;
/// The air around a number's 0–1 box, where Bézier handles and a curve
/// that overshoots stay visible and draggable.
pub(crate) const PAD_Y: f32 = 20.;
pub(crate) const MARKER_R: f32 = 4.;

/// How far past 0 and 1 a handle's y may go and stay in the air around
/// the box, its marker whole.
fn reach() -> f64 {
    f64::from((PAD_Y - MARKER_R - 1.) / PLOT_H)
}

/// Where a handle at `p` is drawn and taken: its y kept in the air around
/// the box, so a handle past it stays in reach.
pub(crate) fn shown(p: [f64; 2]) -> [f64; 2] {
    [p[0], p[1].clamp(-reach(), 1. + reach())]
}

pub(crate) fn curved(ease: Ease) -> bool {
    !matches!(ease, Ease::Linear | Ease::Hold)
}

impl StripValue {
    /// A number curve that does not validate becomes a flat one, so every
    /// edit starts from a valid value.
    pub(crate) fn checked(self) -> Self {
        match self {
            Self::Number(curve) if curve.validate().is_err() => {
                Self::Number(Envelope::linear(vec![[0., 0.], [1., 0.]]))
            }
            value => value,
        }
    }

    pub fn is_color(&self) -> bool {
        !matches!(self, Self::Number(_))
    }

    pub(crate) fn eased(&self) -> bool {
        !matches!(self, Self::Gradient(_))
    }

    pub(crate) fn len(&self) -> usize {
        match self {
            Self::Number(curve) => curve.points.len(),
            Self::Gradient(gradient) => gradient.stops().len(),
        }
    }

    pub(crate) fn point(&self, i: usize) -> [f64; 2] {
        match self {
            Self::Number(curve) => curve.point(i),
            Self::Gradient(gradient) => [f64::from(gradient.stops()[i].t), 0.5],
        }
    }

    pub(crate) fn segment_at(&self, x: f64) -> usize {
        (0..self.len())
            .take_while(|i| self.point(*i)[0] < x)
            .last()
            .unwrap_or(0)
    }

    pub(crate) fn ease(&self, segment: usize) -> Option<Ease> {
        match self {
            Self::Number(curve) => Some(curve.ease(segment)),
            Self::Gradient(_) => None,
        }
    }

    pub(crate) fn set_ease(&mut self, segment: usize, ease: Ease) -> Result<(), String> {
        match self {
            Self::Number(curve) => curve.set_ease(segment, ease).map_err(|e| e.to_string()),
            _ => Err("this value has no eases".into()),
        }
    }

    /// The ends of a curve stay where they are; a gradient's stops may meet.
    pub(crate) fn move_x(&mut self, i: usize, x: f64) {
        match self {
            Self::Number(curve) => {
                let n = curve.points.len();
                if i == 0 || i + 1 >= n {
                    return;
                }
                let y = curve.points[i].value;
                let _ = curve.move_point(i, [inner_x(curve, i, x), y]);
            }
            Self::Gradient(gradient) => {
                if i < gradient.stops().len() {
                    gradient.move_stop(i, x as f32);
                }
            }
        }
    }

    /// The new point changes nothing until it is moved: it lands on the
    /// curve, or in the color there.
    pub(crate) fn insert(&mut self, x: f64) -> Result<usize, String> {
        let most = match self {
            Self::Gradient(_) => MAX_STOPS,
            _ => MAX_POINTS,
        };
        if self.len() >= most {
            return Err(format!("this value holds at most {most} points"));
        }
        match self {
            Self::Number(curve) => curve.insert_point(x).map_err(|e| e.to_string()),
            Self::Gradient(gradient) => Ok(gradient.insert(x as f32)),
        }
    }

    pub(crate) fn remove(&mut self, i: usize) -> Result<(), String> {
        match self {
            Self::Number(curve) => curve.remove_point(i).map_err(|e| e.to_string()),
            Self::Gradient(gradient) => {
                gradient.remove(i);
                Ok(())
            }
        }
    }

    pub(crate) fn color(&self, i: usize) -> Option<Light> {
        match self {
            Self::Number(_) => None,
            Self::Gradient(gradient) => gradient.stops().get(i).map(|stop| stop.color),
        }
    }

    pub(crate) fn set_color(&mut self, i: usize, color: Light) {
        match self {
            Self::Number(_) => {}
            Self::Gradient(gradient) => gradient.set_color(i, color),
        }
    }

    pub(crate) fn head_color(&self, x: f64) -> Light {
        match self {
            Self::Number(curve) => Light::opaque([curve.sample(x).clamp(0., 1.); 3]),
            Self::Gradient(gradient) => gradient.color_at(x as f32),
        }
    }

    pub(crate) fn thumb(&self) -> Thumb {
        match self {
            Self::Number(curve) => Thumb::Curve(curve.clone()),
            Self::Gradient(gradient) => Thumb::Gradient(gradient.clone()),
        }
    }

    /// The same value, to within half an 8-bit step.
    pub(crate) fn close(&self, other: &Self) -> bool {
        let near = |a: f64, b: f64| (a - b).abs() <= 0.5 / 255. + 1e-4;
        let same_ease = |a: Ease, b: Ease| match (a, b) {
            (Ease::Bezier(a), Ease::Bezier(b)) => a.iter().zip(&b).all(|(a, b)| near(*a, *b)),
            (a, b) => a == b,
        };
        match (self, other) {
            (Self::Number(a), Self::Number(b)) => {
                a.points.len() == b.points.len()
                    && a.points.iter().zip(&b.points).all(|(a, b)| {
                        near(a.x, b.x) && near(a.value, b.value) && same_ease(a.ease, b.ease)
                    })
            }
            (Self::Gradient(a), Self::Gradient(b)) => {
                a.stops().len() == b.stops().len()
                    && a.stops().iter().zip(b.stops()).all(|(a, b)| {
                        near(a.t.into(), b.t.into())
                            && a.color
                                .rgb
                                .iter()
                                .chain([&a.color.a])
                                .zip(b.color.rgb.iter().chain([&b.color.a]))
                                .all(|(a, b)| near((*a).into(), (*b).into()))
                    })
            }
            _ => false,
        }
    }
}

/// Keep an inner curve point strictly between its neighbours so `x` stays
/// strictly increasing (v4 curves disallow repeated-`x` jumps; use `mask` or
/// `hold` ease instead).
pub(crate) fn inner_x(curve: &Envelope, i: usize, x: f64) -> f64 {
    let (a, b) = (curve.points[i - 1].x, curve.points[i + 1].x);
    let margin = ((b - a) * 1e-4).max(1e-6);
    let low = (a + margin).min((a + b) * 0.5);
    let high = (b - margin).max((a + b) * 0.5);
    x.clamp(low, high)
}

pub fn gradient_presets() -> Vec<(String, StripValue)> {
    luma_patterns::presets()
        .gradients
        .iter()
        .map(|preset| {
            let stops = preset.gradient.stops.iter().map(|stop| GradientStop {
                t: stop.t as f32,
                color: Light {
                    a: stop.alpha as f32,
                    ..Light::opaque(stop.color)
                },
            });
            (
                preset.name.clone(),
                StripValue::Gradient(Gradient::new(stops)),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests;
