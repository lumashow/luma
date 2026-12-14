//! Ported from zeron (MIT, © 2026 Wing) — crates/ui/src/motion.rs
//!
//! # One curve
//!
//! Everything that moves eases on one spring shape. A second curve would be a
//! second motion language, and the app would read as two apps sharing a
//! window: the only thing that distinguishes a menu pop from a panel slide is
//! how far and for how long, never *how*.
//!
//! Durations come from the ladder — [`SNAP`], [`QUICK`], [`BASE`], [`SWEEP`] —
//! for the same reason the greys do: a new animation picks a rung rather than
//! inventing a number. Loader *periods* ([`PULSE`], [`BREATHE`],
//! [`GRADIENT_SPIN`]) are not on the ladder — they are the length of a loop,
//! not of a transition.
//!
//! Rune runs the spring on the element
//! between commits, so each catalog entry is a [`rune::Spring`] to hand to
//! `.motion(..)`, `.transition_motion(..)` or `.hover_motion(..)`. Reduced
//! motion is Rune's.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use rune::{Anim, Color, Cycle, El, Spring, Transition};

/// The curve is the step response of a spring with damping ratio 0.9 and
/// angular frequency 8.480845 / duration, cut at the duration (where 0.05% of
/// the travel remains). Rune's `Spring { duration, bounce }` is the undamped
/// period, 2π/ω, and bounce 1 − ζ, so the same physics is this.
pub const fn spring(ms: u64) -> Spring {
    Spring::new(
        ms as f32 / 1000.0 * (std::f32::consts::TAU / 8.480_845),
        0.1,
    )
}

pub const SNAP_MS: u64 = 180;
pub const QUICK_MS: u64 = 280;
pub const BASE_MS: u64 = 360;
pub const SWEEP_MS: u64 = 500;

pub const SNAP: Spring = spring(SNAP_MS);
pub const QUICK: Spring = spring(QUICK_MS);
pub const BASE: Spring = spring(BASE_MS);
/// Matches the desktop ChatGPT
/// sidebar's duration as well as its spring shape.
pub const SWEEP: Spring = spring(SWEEP_MS);

pub const FADE_QUICK: Spring = QUICK;
pub const MENU_IN: Spring = QUICK;
pub const MENU_OUT: Spring = MENU_IN;
pub const SURFACE: Spring = SWEEP;
pub const DIALOG_IN: Spring = BASE;
pub const TAB_SLIDE: Spring = QUICK;
pub const COLLAPSE: Spring = BASE;
pub const HOVER_FADE: Spring = QUICK;

/// Loader pulse period, in seconds.
pub const PULSE: f32 = 2.4;
/// The startup mark's breath — slower than [`PULSE`], because it is the only
/// thing on the screen and a quick beat there reads as urgency.
pub const BREATHE: f32 = 3.0;
pub const GRADIENT_SPIN: f32 = 0.75;

/// The catalog's hover: the wash arrives at once and fades out over
/// [`HOVER_FADE`] when the pointer leaves, as the original's CSS transitions
/// did.
pub fn fade_hover(el: El) -> El {
    el.hover_motion(Anim::INSTANT, HOVER_FADE)
}

/// Rune eases a `.hover(..)` style, and a `.bg(..)` that changed between
/// renders, unless told otherwise: a hover
/// leaves over 0.1 s (rune/src/runtime/input/hover.rs:615), and a fill,
/// border or hover colour that changes in a commit rides the element's spring,
/// 0.3 s by default (rune/src/runtime/commit/apply.rs:284), which
/// `.instant_changes()` leaves alone. `Spring::NONE` also lands this
/// element's own layout at once, and its children inherit it unless they set
/// their own `.motion(..)`.
pub fn instant_paint(el: El) -> El {
    el.hover_motion(Anim::INSTANT, Anim::INSTANT)
        .motion(Spring::NONE)
}

pub fn fade_quick(el: El) -> El {
    el.transition(Transition::opacity())
        .transition_motion(FADE_QUICK, FADE_QUICK)
}

pub fn dialog(el: El) -> El {
    el.transition(Transition::scale(0.98).combined(Transition::opacity()))
        .transition_motion(DIALOG_IN, SURFACE)
}

pub const GSPIN_DIM: f32 = 0.1;

pub fn staggered_phase(raw_delta: f32, index: usize, stagger: f32) -> f32 {
    (raw_delta - index as f32 * stagger).rem_euclid(1.0)
}

pub fn pulse_wave(phase: f32) -> f32 {
    0.5 - 0.5 * (phase * std::f32::consts::TAU).cos()
}

pub fn gspin_opacity(t: f32, dim: f32) -> f32 {
    let t = t.rem_euclid(1.0);
    if t < 0.45 {
        lerp(1.0, dim, t / 0.45)
    } else if t < 0.92 {
        dim
    } else {
        lerp(dim, 1.0, (t - 0.92) / 0.08)
    }
}

/// `period` is in seconds; `lag` is in periods behind the shared clock (a
/// staggered cell's `index · stagger`). Every loop on one period stays in phase.
pub fn pulse(period: f32, lag: f32, low: f32, high: f32) -> Cycle {
    cycle(period, lag, Wave::Pulse { low, high })
}

pub fn gspin(period: f32, lag: f32, dim: f32) -> Cycle {
    cycle(period, lag, Wave::Gspin { dim })
}

#[derive(Clone, Copy)]
enum Wave {
    Pulse { low: f32, high: f32 },
    Gspin { dim: f32 },
}

impl Wave {
    fn at(self, phase: f32) -> f32 {
        match self {
            Wave::Pulse { low, high } => low + (high - low) * pulse_wave(phase),
            Wave::Gspin { dim } => gspin_opacity(phase, dim),
        }
    }

    fn key(self) -> (u8, u32, u32) {
        match self {
            Wave::Pulse { low, high } => (0, low.to_bits(), high.to_bits()),
            Wave::Gspin { dim } => (1, dim.to_bits(), 0),
        }
    }
}

/// A cosine sampled at 48 points is within 0.2% of itself
/// between them, under what an 8-bit opacity can show.
const STOPS: usize = 48;

/// A `Cycle` takes `&'static` stops, and a loader asks for the same few waves
/// every frame, so each wave is built once and kept for the process.
fn stops(wave: Wave) -> &'static [(f32, f32)] {
    type Waves = Mutex<HashMap<(u8, u32, u32), &'static [(f32, f32)]>>;
    static WAVES: LazyLock<Waves> = LazyLock::new(Default::default);
    let mut waves = WAVES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    waves.entry(wave.key()).or_insert_with(|| {
        let stops: Vec<(f32, f32)> = (0..=STOPS)
            .map(|i| {
                let at = i as f32 / STOPS as f32;
                (at, wave.at(at))
            })
            .collect();
        Box::leak(stops.into_boxed_slice())
    })
}

fn cycle(period: f32, lag: f32, wave: Wave) -> Cycle {
    Cycle {
        period,
        phase: lag,
        stops: stops(wave),
        still: wave.at((-lag).rem_euclid(1.0)),
        fps: Cycle::DISPLAY_RATE,
    }
}

pub fn lerp(from: f32, to: f32, t: f32) -> f32 {
    from + (to - from) * t
}

/// A sliding region reveals its content by *uncovering* it, which on its own
/// reads as content sitting still behind a moving window — every row already at
/// full strength, cut off mid-glyph by the clip. Fading the content in as the
/// region grows is what makes the two read as one gesture. Content reaches full
/// strength here rather than at the very end: the tail of an ease-out is slow,
/// and content still visibly fading while the edge has all but stopped reads as
/// the panel waiting for its own contents.
pub const REVEAL_AT: f32 = 0.6;

/// The opacity content wears at `openness` — how much of its resting size the
/// region showing it currently has, `0.0..=1.0`.
#[must_use]
pub fn reveal_opacity(openness: f32) -> f32 {
    (openness.clamp(0.0, 1.0) / REVEAL_AT).min(1.0)
}

/// Blend two colors by `t` the way the browser transitions them: component
/// interpolation in sRGB with premultiplied alpha — a wash fading in from
/// transparent brightens without passing through grey.
pub fn mix(from: Color, to: Color, t: f32) -> Color {
    use crate::color::to_srgb;
    let t = t.clamp(0.0, 1.0);
    if t <= 0.0 {
        return from;
    }
    if t >= 1.0 {
        return to;
    }
    let (f, g) = (to_srgb(from), to_srgb(to));
    let a = lerp(f[3], g[3], t);
    if a <= f32::EPSILON {
        return to.alpha(0.0);
    }
    let channel = |i: usize| rune::color::srgb_decode(lerp(f[i] * f[3], g[i] * g[3], t) / a);
    Color {
        r: channel(0),
        g: channel(1),
        b: channel(2),
        a,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_close(actual: f32, expected: f32, tol: f32, ctx: &str) {
        assert!(
            (actual - expected).abs() <= tol,
            "{ctx}: got {actual}, expected {expected} ±{tol}"
        );
    }

    #[test]
    fn pulse_wave_endpoints() {
        assert_close(pulse_wave(0.0), 0.0, 1e-6, "wave start");
        assert_close(pulse_wave(0.5), 1.0, 1e-6, "wave peak");
        assert_close(pulse_wave(1.0), 0.0, 1e-6, "wave end");
    }

    #[test]
    fn stagger_wraps_and_orders_cells() {
        const STAGGER: f32 = 0.15 / 2.4;
        assert_close(staggered_phase(0.0, 0, STAGGER), 0.0, 1e-6, "cell 0");
        assert_close(
            staggered_phase(0.0, 1, STAGGER),
            1.0 - STAGGER,
            1e-5,
            "cell 1 wraps",
        );
        assert_close(
            staggered_phase(0.3, 2, STAGGER),
            staggered_phase(0.3 + 1.0, 2, STAGGER),
            2e-6,
            "periodic",
        );
    }

    #[test]
    fn lerp_basics() {
        assert_eq!(lerp(208.0, 400.0, 0.0), 208.0);
        assert_eq!(lerp(208.0, 400.0, 1.0), 400.0);
        assert_eq!(lerp(0.0, 10.0, 0.5), 5.0);
    }

    #[test]
    fn mix_endpoints_and_transparent_blend() {
        use crate::color::{lightness, to_srgb};
        let rest = crate::glass::neutral(0.235);
        let hover = crate::glass::neutral(0.29);
        assert_eq!(mix(rest, hover, 0.0), rest);
        assert_eq!(mix(rest, hover, 1.0), hover);
        assert_eq!(mix(rest, hover, -1.0), rest, "t clamps low");
        assert_eq!(mix(rest, hover, 2.0), hover, "t clamps high");

        let mid = mix(rest, hover, 0.5);
        assert!(lightness(mid) > lightness(rest) && lightness(mid) < lightness(hover));

        let wash = crate::glass::ink(0.06);
        let half = mix(Color::TRANSPARENT, wash, 0.5);
        assert!((half.a - 0.03).abs() < 1e-4, "alpha midpoint {}", half.a);
        let [r, g, b, _] = to_srgb(half);
        assert!(
            r > 0.99 && g > 0.99 && b > 0.99,
            "white wash keeps its hue: {half:?}"
        );
    }

    #[test]
    fn gspin_pulse_shape() {
        assert_close(gspin_opacity(0.0, 0.1), 1.0, 1e-6, "cycle start");
        assert_close(gspin_opacity(0.45, 0.1), 0.1, 1e-6, "fully dim");
        assert_close(gspin_opacity(0.9, 0.1), 0.1, 1e-6, "rest band");
        assert_close(gspin_opacity(1.0, 0.1), 1.0, 1e-6, "wraps to full");
        let mid_fall = gspin_opacity(0.2, 0.1);
        assert!(mid_fall > 0.1 && mid_fall < 1.0, "eases down");
        let mid_rise = gspin_opacity(0.96, 0.1);
        assert!(mid_rise > 0.1 && mid_rise < 1.0, "eases up");
    }

    #[test]
    fn content_fades_in_with_the_region_and_arrives_before_it_does() {
        assert_eq!(reveal_opacity(0.0), 0.0, "a closed region shows nothing");
        assert_eq!(reveal_opacity(1.0), 1.0, "an open one shows everything");
        assert_eq!(reveal_opacity(REVEAL_AT), 1.0, "full strength at the mark");
        let mut previous = 0.0;
        for step in 0..=100 {
            let opacity = reveal_opacity(step as f32 / 100.0);
            assert!(
                (0.0..=1.0).contains(&opacity),
                "opacity escaped the unit interval at {step}: {opacity}"
            );
            assert!(opacity >= previous, "the fade went backwards at {step}");
            previous = opacity;
        }
        assert_eq!(reveal_opacity(1.000_001), 1.0);
        assert_eq!(reveal_opacity(-0.5), 0.0);
    }
}
