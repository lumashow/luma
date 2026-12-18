//! If anything above this module hardcodes an `0x…`, that's the bug.
//!
//! # The ground is the floor
//!
//! Depth is never a darker slice; a divider is a *lighter*
//! hairline ([`trim`], [`border`]).
//!
//! Hue appears only for *meaning* ([`primary`], [`status_ok`], [`signal`]).

use rune::Color;

use crate::color::{hsla, rgb, rgba, to_srgb};

/// Planes are one channel rather than three because every one of them is
/// achromatic by rule, and because a seam's brightness is a *function* of the
/// planes it divides — which needs a number, not a colour. [`grey`] is the only
/// way one of these becomes paint, so a rung and the number it is cannot drift.
const GROUND: u8 = 0x18;
/// Zeron's window sits `0x0a` under its
/// page (`#0e0e10` under `#18181b`); this is the same step down from
/// [`GROUND`], kept achromatic like every rung here.
const FRAME: u8 = GROUND - 0x0a;
const CARD: u8 = 0x1c;
const STRIPE: u8 = 0x1f;
const TRIM: u8 = 0x21;
const BAND: u8 = 0x23;
const CONTROL: u8 = 0x24;
const CHROME_PLANE: u8 = 0x26;
const APEX: u8 = 0x2d;
const HOVER: u8 = 0x39;

/// Achromatic by construction — a plane that wanted a
/// tint would be depth carried by hue, which this ladder does not do.
fn grey(value: u8) -> Color {
    rgb(u32::from_be_bytes([0, value, value, value]))
}

pub fn frame() -> Color {
    grey(FRAME)
}

pub fn background() -> Color {
    grey(GROUND)
}

/// The faintest lift the ladder has, which is all a body needs —
/// what separates it from the ground is that it is *above* it at all.
pub fn card() -> Color {
    grey(CARD)
}

pub fn stripe() -> Color {
    grey(STRIPE)
}

/// *Lighter* than the ground
/// it divides, which is what a divider has to be once the ladder climbs — a
/// darker slice would read as a hole rather than a line.
pub fn trim() -> Color {
    grey(TRIM)
}

pub fn band() -> Color {
    grey(BAND)
}

pub fn control() -> Color {
    grey(CONTROL)
}

/// The sidebar: the one region raised above the content ground because it is
/// *chrome* and not content. The whole depth model in one step — the app's
/// subject matter is the floor, and the frame around it is what stands proud.
pub fn chrome_plane() -> Color {
    grey(CHROME_PLANE)
}

/// Everything that sits on top of everything else
/// shares one rung.
///
/// The chat's composer is *not* this. It floats, so it keeps its coverage
/// ([`crate::glass::card_bg`] over the thread's ground) and lands where that
/// puts it — `#1f1f1f`, not this rung. A rung is what an opaque surface takes,
/// not a promise about every pixel above it.
pub fn apex() -> Color {
    grey(APEX)
}

/// Achromatic where the reference's
/// own selected row is a hair warm (`#393838`); a plane that carried a tint
/// would be depth by hue, which this ladder does not do.
///
/// A row on a glass surface washes instead of taking this — see [`apex`] for
/// why that is the same distinction, not a second one.
pub fn hover() -> Color {
    grey(HOVER)
}

/// The one downward-depth device left on this ladder, and deliberately: a
/// control's outline is a *component* decision, not a shell plane, and the
/// reference measures no control border to derive a lighter one from.
pub fn control_border() -> Color {
    rgb(0x080808)
}

/// One step brighter than the brightest plane, so it reads over any of them.
pub fn border() -> Color {
    rgb(0x3f3f3f)
}

/// How far a rule has to clear the brighter of the two planes it divides before
/// it reads as a line rather than as one more value step.
///
/// Solved from the reference's own two seams, which are the only measured
/// points there are. `#181818` against itself is ruled `#2b2b2b`, and with no
/// step between the planes that fixes the lift alone: `43 − 24 = 19`. `#262626`
/// against `#181818` is ruled `#484848`, and what the lift does not account for
/// is left to the planes' own step — a seam between *different* planes is read
/// from the darker side too, so it has to clear that side by the step it
/// already sees, on top of this.
///
/// # The step is counted once, and lands one under
///
/// `72 − 38 − 19 = 15` against a step of `38 − 14 = 14`, so the exact fit is
/// fifteen-fourteenths of a step. [`rule`] counts the step **once** and the
/// seam between those two planes therefore comes out `#474747`, one value
/// under the reference's `#484848`. That is a choice, not a rounding nobody
/// noticed: two measured points fitted with two free parameters is a lookup
/// table wearing an equation's clothes — it would predict nothing about a
/// third seam — and 1/255 of grey is beneath what the eyedropper that produced
/// these numbers can resolve. The seam of a plane against itself is exact. The
/// tests assert against the *measured* greys with that one value of slack
/// named, so neither the fit nor its cost can drift unnoticed.
const SEAM_LIFT: u8 = 0x13;

/// The rule between two planes, *as a function of what it separates* — which is
/// the whole point: a seam is not a colour anyone picks. Move a plane and every
/// seam touching it moves too, so no seam can go stale the way a hand-copied
/// constant would.
pub fn seam(a: Color, b: Color) -> Color {
    rule(value_of(a), value_of(b))
}

/// Reads one channel because planes are achromatic
/// by rule, which the `planes_carry_no_hue` test holds.
fn value_of(plane: Color) -> u8 {
    (to_srgb(plane)[0].clamp(0., 1.) * 255.).round() as u8
}

fn rule(a: u8, b: u8) -> Color {
    let (dark, bright) = (a.min(b), a.max(b));
    grey(
        bright
            .saturating_add(bright - dark)
            .saturating_add(SEAM_LIFT),
    )
}

pub fn accent() -> Color {
    rgb(0x619ec9)
}

/// The one accent, used only for meaning (checked, selected).
pub fn primary() -> Color {
    rgb(0x88c0d0)
}

pub fn status_ok() -> Color {
    rgb(0x10b981)
}

pub fn status_warn() -> Color {
    rgb(0xf59e0b)
}

pub fn status_bad() -> Color {
    rgb(0xf43f5e)
}

pub fn playhead() -> Color {
    rgb(0xf1b467)
}

/// The three frequency bands of a rekordbox-style waveform: bass, mids, air.
/// They are the data's colors, not the panel's. They are named here so this
/// crate stays the one place a color is written down.
pub fn waveform_low() -> Color {
    rgb(0x0055e2)
}

pub fn waveform_mid() -> Color {
    rgb(0xf2aa3c)
}

pub fn waveform_high() -> Color {
    rgb(0xffffff)
}

/// The whole track in the timeline's minimap: one quiet shape, so the lens and
/// the clips drawn over it read first.
pub fn waveform_overview() -> Color {
    grey(0x5a)
}

/// A hash into a fixed palette rather than a stored color, so the same pattern
/// reads the same in every venue without anything having to remember it. A
/// change to the hash changes the color of every clip.
pub fn pattern(pattern_id: &str) -> Color {
    const PALETTE: [u32; 8] = [
        0x8b5cf6, 0xec4899, 0xf59e0b, 0x10b981, 0x3b82f6, 0xef4444, 0x06b6d4, 0xf97316,
    ];
    let mut hash: i32 = 0;
    for byte in pattern_id.bytes() {
        hash = hash.wrapping_mul(31).wrapping_add(i32::from(byte));
    }
    rgb(PALETTE[hash.unsigned_abs() as usize % PALETTE.len()])
}

pub fn danger() -> Color {
    rgb(0xe34671)
}

/// Opacity rather than a grey of
/// its own, so one value dims a control's fill, border and label together
/// whatever they are.
pub const DISABLED_OPACITY: f32 = 0.5;

pub fn foreground() -> Color {
    rgb(0xe4e4e4)
}

/// Placeholders and de-emphasised text: [`foreground`] at
/// [`glass::TEXT_SECONDARY`] rather than a grey, so it sits on any plane the
/// way the primary does.
///
/// [`glass::TEXT_SECONDARY`]: crate::glass::TEXT_SECONDARY
pub fn muted_foreground() -> Color {
    // 0x99 is TEXT_SECONDARY (60%) of 0xff.
    rgba(0xe4e4e499)
}

pub fn foreground_90() -> Color {
    rgba(0xe4e4e4e6)
}

/// Named here
/// so it stays a value with an owner.
pub fn param_label() -> Color {
    rgb(0x9ca3af)
}

/// A formula rather than a baked table, so there
/// is one place to keep it right.
pub fn plot_trace(index: usize) -> Color {
    hsla((index % 12) as f32 * 30. / 360., 0.82, 0.62, 1.)
}

pub fn aim_pan() -> Color {
    plot_trace(6)
}

/// [`plot_trace`]'s magenta is the
/// hue farthest from [`aim_pan`] that is not the playhead's.
pub fn aim_tilt() -> Color {
    plot_trace(10)
}

pub fn foreground_alpha(alpha: f32) -> Color {
    foreground().alpha(alpha)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Signal {
    Number,
    Vector,
    Color,
    Points,
    Coordinate,
}

impl Signal {
    pub const ALL: [Signal; 5] = [
        Signal::Number,
        Signal::Vector,
        Signal::Color,
        Signal::Points,
        Signal::Coordinate,
    ];

    /// What a legend calls the colour.
    pub fn label(self) -> &'static str {
        match self {
            Signal::Number => "Number",
            Signal::Vector => "Vector",
            Signal::Color => "Color",
            Signal::Points => "Points",
            Signal::Coordinate => "Coordinate",
        }
    }
}

/// A signal's hue: one lightness and chroma for all five, so none shouts
/// over the others, and hues far enough apart to tell at a wire's width.
pub fn signal(kind: Signal) -> Color {
    let hue = match kind {
        Signal::Number => 75.,
        Signal::Vector => 190.,
        Signal::Color => 335.,
        Signal::Points => 290.,
        Signal::Coordinate => 245.,
    };
    crate::glass::oklch(0.76, 0.12, hue)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_frame_is_a_grey_under_the_ground() {
        let frame = frame();
        assert!(frame.r == frame.g && frame.g == frame.b);
        assert!(frame.r < background().r);
    }

    /// The two seams the reference actually measures, named here as the
    /// *measured* greys and not as whatever [`rule`] happens to return — a test
    /// that restates the implementation is green forever and holds nothing.
    ///
    /// One value of slack, for the reason [`SEAM_LIFT`] gives. Widen this and
    /// the rule has stopped being a fit to the reference at all.
    #[test]
    fn the_seam_rule_lands_on_the_measured_seams() {
        for (planes, measured) in [((0x26, 0x18), 0x48_u8), ((0x18, 0x18), 0x2b)] {
            let derived = value_of(rule(planes.0, planes.1));
            assert!(
                derived.abs_diff(measured) <= 1,
                "seam({:#04x}, {:#04x}) is {derived:#04x}, reference {measured:#04x}",
                planes.0,
                planes.1
            );
        }
    }

    #[test]
    fn a_seam_does_not_care_which_side_is_named_first() {
        assert_eq!(
            seam(chrome_plane(), background()),
            seam(background(), chrome_plane())
        );
    }

    #[test]
    fn the_ladder_climbs_from_the_ground() {
        let rungs = [
            GROUND,
            CARD,
            STRIPE,
            TRIM,
            BAND,
            CONTROL,
            CHROME_PLANE,
            APEX,
            HOVER,
        ];
        assert!(rungs.windows(2).all(|pair| pair[0] < pair[1]));
    }

    #[test]
    fn signals_differ() {
        for (i, a) in Signal::ALL.iter().enumerate() {
            for b in &Signal::ALL[i + 1..] {
                assert_ne!(signal(*a), signal(*b), "{a:?} and {b:?}");
            }
        }
    }

    #[test]
    fn planes_carry_no_hue() {
        let plane = grey(CHROME_PLANE);
        assert_eq!(plane.r, plane.g);
        assert_eq!(plane.g, plane.b);
    }
}
