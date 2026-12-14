//! [`Gradient`] owns the invariants (stops sorted by `t`, positions in
//! `0..=1`, including empty and single-color values) and every mutator
//! preserves them. [`Gradient::move_stop`] clamps a drag between its
//! neighbours, so a stop can never cross another and indices are stable for
//! the whole drag: no caller has to re-sort and then search for the stop it
//! was dragging.
//!
//! The bar is flat before the first stop and after the last, and each
//! adjacent pair blends in OKLab, matching the runtime's perceptual
//! interpolation.

pub use crate::color::Light;
use luma_patterns::color_space;
use luma_ui_base::color::to_srgb;
use luma_ui_base::instant_paint;
use rune::Color;
use rune::{El, el, row};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GradientStop {
    /// `0..=1` along the bar.
    pub t: f32,
    pub color: Light,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Gradient {
    stops: Vec<GradientStop>,
}

impl Gradient {
    #[must_use]
    pub fn new(stops: impl IntoIterator<Item = GradientStop>) -> Self {
        let mut stops: Vec<GradientStop> = stops
            .into_iter()
            .map(|stop| GradientStop {
                t: stop.t.clamp(0., 1.),
                ..stop
            })
            .collect();
        stops.sort_by(|a, b| a.t.total_cmp(&b.t));
        Self { stops }
    }

    #[must_use]
    pub fn stops(&self) -> &[GradientStop] {
        &self.stops
    }

    #[must_use]
    pub fn color_at(&self, t: f32) -> Light {
        let t = t.clamp(0., 1.);
        let (Some(first), Some(last)) = (self.stops.first(), self.stops.last()) else {
            return Light::BLACK;
        };
        if t < first.t {
            return first.color;
        }
        if t >= last.t {
            return last.color;
        }
        let right = self.stops.partition_point(|stop| stop.t <= t);
        let (a, b) = (self.stops[right - 1], self.stops[right]);
        let mix = (t - a.t) / (b.t - a.t);
        Light {
            rgb: color_space::interpolate(a.color.channels(), b.color.channels(), f64::from(mix))
                .map(|v| v as f32),
            a: a.color.a + (b.color.a - a.color.a) * mix,
        }
    }

    /// The new stop carries the gradient's own color at `t`, so it is
    /// invisible until dragged, which is what clicking a bar should do.
    pub fn insert(&mut self, t: f32) -> usize {
        let t = t.clamp(0., 1.);
        let stop = GradientStop {
            t,
            color: if self.stops.is_empty() {
                Light::WHITE
            } else {
                self.color_at(t)
            },
        };
        let index = self.stops.partition_point(|s| s.t <= t);
        self.stops.insert(index, stop);
        index
    }

    pub fn move_stop(&mut self, index: usize, t: f32) -> f32 {
        let floor = if index > 0 {
            self.stops[index - 1].t
        } else {
            0.
        };
        let ceil = self.stops.get(index + 1).map_or(1., |next| next.t);
        let t = t.clamp(0., 1.).clamp(floor, ceil);
        self.stops[index].t = t;
        t
    }

    pub fn set_color(&mut self, index: usize, color: Light) {
        self.stops[index].color = color;
    }

    pub fn remove(&mut self, index: usize) -> bool {
        if index >= self.stops.len() {
            return false;
        }
        self.stops.remove(index);
        true
    }
}

/// The OKLab gradient takes the sRGB-encoded channels as if they were
/// linear: the reference's rainbow reads G = t^1.5 from red to yellow, which
/// only that reproduces. Rune's gradients blend in premultiplied linear sRGB
/// and take at most 16 stops, so each pair is its own segment, sampled into
/// this many linear steps.
const OKLAB_STEPS: usize = 8;

pub fn gradient_fill(gradient: &Gradient, radius: f32) -> El {
    let stops = gradient.stops();
    let mut bar = instant_paint(row())
        .w_full()
        .h_full()
        .radius(radius)
        .clip_rounded(radius);
    if let Some(first) = stops.first().filter(|first| first.t > 0.) {
        bar = bar.child(el().h_full().w_frac(first.t).fill(first.color.display()));
    }
    for pair in stops.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        let lab = |light: Light| {
            let [r, g, b, a] = to_srgb(light.display());
            Color { r, g, b, a }.to_oklab()
        };
        let (from, to) = (lab(a.color), lab(b.color));
        let points: Vec<(f32, Color)> = (0..=OKLAB_STEPS)
            .map(|k| {
                let f = k as f32 / OKLAB_STEPS as f32;
                let c = Color::from_oklab(std::array::from_fn(|i| from[i] + (to[i] - from[i]) * f));
                let linear = |v: f32| color_space::srgb_decode(f64::from(v)) as f32;
                let color = Color {
                    r: linear(c.r),
                    g: linear(c.g),
                    b: linear(c.b),
                    a: c.a,
                };
                (f, color)
            })
            .collect();
        bar = bar.child(
            el().h_full()
                .w_frac(b.t - a.t)
                .linear_gradient(std::f32::consts::FRAC_PI_2, points),
        );
    }
    if let Some(last) = stops.last().filter(|last| last.t < 1.) {
        bar = bar.child(el().h_full().w_frac(1. - last.t).fill(last.color.display()));
    }
    bar
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stop(t: f32, r: f32) -> GradientStop {
        GradientStop {
            t,
            color: Light {
                rgb: [r, 0., 0.],
                a: 1.,
            },
        }
    }

    fn ts(gradient: &Gradient) -> Vec<f32> {
        gradient.stops().iter().map(|s| s.t).collect()
    }

    fn assert_sorted(gradient: &Gradient) {
        assert!(
            gradient.stops().windows(2).all(|p| p[0].t <= p[1].t),
            "stops out of order: {:?}",
            ts(gradient)
        );
    }

    #[test]
    fn construction_establishes_the_invariants() {
        let g = Gradient::new([stop(0.9, 1.), stop(-0.5, 0.), stop(0.4, 0.5)]);
        assert_eq!(ts(&g), vec![0., 0.4, 0.9]);
        assert_sorted(&g);

        assert_eq!(Gradient::new([]).stops().len(), 0);
        let single = Gradient::new([stop(0.5, 1.)]);
        assert_eq!(single.stops(), &[stop(0.5, 1.)]);
        for t in [-1., 0., 0.5, 1., 2.] {
            assert_eq!(single.color_at(t), stop(0.5, 1.).color);
        }
    }

    #[test]
    fn a_moved_stop_cannot_cross_its_neighbours() {
        let mut g = Gradient::new([stop(0.2, 0.), stop(0.5, 0.5), stop(0.8, 1.)]);
        assert_eq!(g.move_stop(1, 0.99), 0.8);
        assert_eq!(g.move_stop(1, 0.01), 0.2);
        assert_sorted(&g);
        assert_eq!(g.move_stop(0, -1.), 0.);
        assert_eq!(g.move_stop(2, 2.), 1.);
        assert_sorted(&g);
        assert_eq!(g.move_stop(1, 0.6), 0.6);
        assert_eq!(ts(&g), vec![0., 0.6, 1.]);
    }

    #[test]
    fn insertion_keeps_order_and_samples_the_bar() {
        let mut g = Gradient::new([stop(0., 0.), stop(1., 1.)]);
        let before = g.clone();
        let inserted_color = g.color_at(0.25);
        let index = g.insert(0.25);
        assert_eq!(index, 1);
        assert_sorted(&g);
        assert_eq!(g.stops()[1].color, inserted_color);
        for t in [0.1, 0.5, 0.75, 0.9] {
            assert!((g.color_at(t).rgb[0] - before.color_at(t).rgb[0]).abs() < 1e-5);
        }
    }

    #[test]
    fn removal_can_clear_a_palette_and_insertion_restores_one_color() {
        let mut g = Gradient::new([stop(0., 0.), stop(0.5, 0.5), stop(1., 1.)]);
        assert!(g.remove(1));
        assert!(g.remove(0));
        assert!(g.remove(0));
        assert!(!g.remove(0));
        assert!(g.stops().is_empty());
        assert_eq!(g.color_at(0.5), Light::BLACK);
        assert_eq!(g.insert(0.5), 0);
        assert_eq!(g.stops().len(), 1);
        assert_eq!(g.color_at(0.5), Light::WHITE);
    }

    #[test]
    fn color_at_interpolates() {
        let g = Gradient::new([stop(0.25, 0.), stop(0.75, 1.)]);
        assert_eq!(g.color_at(0.).rgb[0], 0.);
        assert_eq!(g.color_at(1.).rgb[0], 1.);
        let engine = color_space::interpolate([0.; 3], [1., 0., 0.], 0.5);
        assert!((f64::from(g.color_at(0.5).rgb[0]) - engine[0]).abs() < 1e-6);
    }

    #[test]
    fn a_wide_color_displays_in_range() {
        let green = Light {
            rgb: [0., 1., 0.],
            a: 1.,
        };
        let shown = green.display_srgb();
        assert!(shown.iter().all(|v| (0. ..=1.).contains(v)));
        assert!(
            shown[1] > 0.8 && shown[0] < 0.5 && shown[2] < 0.5,
            "{shown:?}"
        );
        let linear = green.display();
        assert!(
            [linear.r, linear.g, linear.b]
                .iter()
                .all(|v| (0. ..=1.).contains(v))
        );
    }

    #[test]
    fn coincident_stops_select_the_color_after_the_jump() {
        let g = Gradient::new([stop(0., 0.), stop(0.5, 0.), stop(0.5, 1.), stop(1., 1.)]);
        assert_eq!(g.color_at(0.499).rgb[0], 0.);
        assert_eq!(g.color_at(0.5).rgb[0], 1.);
    }
}
