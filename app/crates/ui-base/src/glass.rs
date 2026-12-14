//! Adapted from zeron (MIT, © 2026 Wing) — `crates/ui/src/theme.rs`.
//!
//! Luma paints two surfaces, and which one a component belongs to is decided by
//! *what it is*, not by which crate it lives in:
//!
//! - [`crate::ladder`] — **planes and instrument surfaces.** The shell's three
//!   structural planes, tab contents, controls, tables, the graph canvas, the
//!   timeline. The ladder's greys.
//! - [`glass`] — **what floats.** Menus, popovers, overlay grounds, the washes
//!   and inks interactive states take on a translucent surface.
//!
//! # One ladder, two coverages
//!
//! Every surface here is a rung
//! of [`crate::ladder`] taken to a coverage — [`panel`] is the ladder's ground,
//! [`glass`] the chrome plane above it, [`overlay`] the apex above that — so
//! the two tiers read as one climb (`18 → 26 → 2d`) and there is exactly one
//! place a grey is written down.
//!
//! # What a plane may spend on the blur
//!
//! A translucent surface's brightness is set partly by whatever is behind the
//! window, so a coverage costs a plane some of its rung. Whether that is worth
//! paying is decided by **what the plane carries**, not by where it sits:
//!
//! - the window's one root fill is [`glass`] — chrome, so the blur is the
//!   point;
//! - the workspace panel is [`crate::ladder::background`], **opaque** — it
//!   carries instrument surfaces, and a waveform read through a blurred
//!   desktop is a waveform you cannot read;
//! - the thread column is [`panel_opaque`], the same ground at full coverage —
//!   it scrolls, and a transcript that scrolls needs its ends dissolved.
//!
//! So the rule is: **a structural plane is opaque** — because it carries an
//! instrument, or because it carries scrolling content whose edges have to be
//! faded. Only what genuinely *floats* takes a coverage.
//!
//! The second half of that is the less obvious one. A fade band is an overlay
//! painted **on** its plane, so it can only disappear into a colour it can
//! name; a translucent plane's on-screen tone is its rung composited over
//! whatever is behind the *window*, which no band can match at any tint. The
//! thread column read as a dark strip under its own header for exactly that
//! reason, at every tint tried. Opaque, the band and the plane are one token,
//! and they agree by construction rather than by calibration.
//!
//! [`ink`], [`wash`] and [`hairline`] are the exception, and deliberately so:
//! they are alpha over neutral white, which is what a translucent surface's
//! own states have to be — an opaque grey plate on a translucent plane paints
//! out the tint that is the point of the tier.
//!
//! # One appearance
//!
//! zeron ships two designed appearances. Luma is dark-only — there is no light
//! mode to design against, and shipping the unreachable half would be a second
//! palette nobody paints. [`generation`] survives that simplification on
//! purpose: the markdown renderer's cross-frame cache bakes a resolved colour
//! into every run, so it needs *some* token saying "the palette moved".

use std::sync::atomic::{AtomicU32, Ordering};

use rune::{Color, Shadow};

use crate::ladder;

static GENERATION: AtomicU32 = AtomicU32::new(0);

/// Anything caching a *resolved* color
/// compares this and drops everything when it moves.
#[must_use]
pub fn generation() -> u32 {
    GENERATION.load(Ordering::Relaxed)
}

/// Nothing calls this yet; it is the one function a second appearance would
/// call, and naming it here is what keeps that change local.
pub fn invalidate() {
    GENERATION.fetch_add(1, Ordering::Relaxed);
}

// The alpha families exist as separate functions rather than one `alpha(a)`
// because they do not move together when the field behind them changes: on a
// bright backdrop an edge needs *more* ink and a plate needs *less*, and a
// scrim must stay black while a fill flips to soft-black. That divergence is
// precisely what a light mode would have to express, so the families are the
// seam a second appearance is added at — one `match` per family, no call site
// touched.
//
// Alphas are quoted at every call site in dark-mode terms; a family, not a
// call site, is where a second appearance would derive its own value.

/// Fills rest on transparent *white* at zero alpha, never on transparent
/// black: an opaque wash mid-fade flashes dark over these near-black planes.
#[must_use]
pub fn ink(alpha: f32) -> Color {
    Color::WHITE.alpha(alpha)
}

/// Separate from [`ink`] because edges and fills scale in opposite directions
/// when the field brightens — the distinction is what makes a light mode a
/// palette change.
#[must_use]
pub fn hairline(alpha: f32) -> Color {
    Color::WHITE.alpha(alpha)
}

/// Interactive-state wash: a softened [`ink`] that stops short of pure white,
/// so a hover plate reads as tinted glass rather than paint. Its strengths are
/// zeron's: [`WASH_SUBTLE`], [`WASH_PRESSED`], [`WASH_REST`].
#[must_use]
pub fn wash(alpha: f32) -> Color {
    crate::color::hsla(0.0, 0.0, 0.92, alpha)
}

/// Recessed **shade**: always black, at every appearance. The family that
/// *subtracts* light — a modal backdrop ([`scrim`]) and the recessed strip a
/// palette's header and footer sit on ([`band`]) are the same gesture at two
/// strengths, and neither has a tone to flip. A "light scrim" of white would
/// wash a modal out instead of seating it.
///
/// This is the one family with no ladder rung behind it, and deliberately so:
/// the ladder climbs from its ground and has nothing below the floor, so
/// *recessed* cannot be a rung. It has to be paint that removes light.
#[must_use]
pub fn scrim(alpha: f32) -> Color {
    Color::BLACK.alpha(alpha)
}

pub const SCRIM_ALPHA: f32 = 0.60;

/// The card blurs its own backdrop; the surrounding plane only dims the
/// shell. Lighter than [`SCRIM_ALPHA`], because the shell underneath
/// is meant to stay legible — a lighting desk's stage should still read as a
/// stage while you pick a track to put on it, and a blackout would say the
/// dialog had replaced the app rather than risen above it.
pub const DIALOG_SCRIM_ALPHA: f32 = 0.45;

/// macOS is the only platform where the compositor guarantees a blur behind a
/// translucent window; everywhere else a merely *transparent* panel shows the
/// raw desktop through it, so the glass tier resolves opaque and every call
/// site below keeps painting without knowing which happened.
pub const GLASS_ALPHA: f32 = if cfg!(target_os = "macos") { 0.80 } else { 1.0 };

/// Lower than [`GLASS_ALPHA`] on purpose: the
/// ground is the plane the eye reads *through* the least, so it can spend more
/// of its coverage on the blur behind it — and where the shell has already
/// painted it opaque, the coverage costs nothing at all.
pub const PANEL_ALPHA: f32 = if cfg!(target_os = "macos") { 0.50 } else { 1.0 };

/// Rune samples an element's backdrop on every backend; the opaque fallbacks
/// below stay for the day a backend cannot.
pub const BACKDROP_BLUR_SUPPORTED: bool = true;

/// Floating menus share the frosted backdrop pass with dialogs. Enough tint
/// that a busy control under a menu (a curve, a gradient) does not read
/// through it, while the blurred scene still gives the surface depth.
pub const OVERLAY_ALPHA: f32 = if BACKDROP_BLUR_SUPPORTED { 0.85 } else { 1.0 };

pub const DIALOG_ALPHA: f32 = if BACKDROP_BLUR_SUPPORTED { 0.62 } else { 1.0 };

/// The sidebar's own rung, so a chrome surface anywhere in the app lands
/// where the sidebar is.
#[must_use]
pub fn glass() -> Color {
    tinted(ladder::chrome_plane(), GLASS_ALPHA)
}

/// No plane in the shell takes this — every structural plane is opaque (see the
/// module docs), so this is the coverage a *floating* surface reaches for when
/// it wants the ground's rung rather than the apex. Anything painted **on** a
/// ground wants [`panel_opaque`] instead.
#[must_use]
pub fn panel() -> Color {
    tinted(ladder::background(), PANEL_ALPHA)
}

/// [`panel`] is this colour at [`PANEL_ALPHA`], and the coverage is the part
/// that does not travel: it is what the plane spends on the blur *behind the
/// window*. Anything painted **on** the ground — a fade band, a dissolve, a
/// mask — has the ground behind it rather than the desktop, so reusing
/// [`panel`] there paints a second half-coverage of the same tone over a
/// surface that already has it: too dark to match the ground, and too
/// transparent to hide what it is covering.
///
/// So this is what a structural plane and everything painted on it both ask
/// for — the thread column and the fade bands at its ends are the same token,
/// which is what makes them match. Same colour, one
/// definition, two coverages — two functions rather than an alpha argument
/// nobody would know how to pick.
#[must_use]
pub fn panel_opaque() -> Color {
    tinted(ladder::background(), 1.0)
}

/// The ladder's brightest plane, so a thing that floats over the chrome
/// still reads above it.
#[must_use]
pub fn overlay() -> Color {
    tinted(ladder::apex(), OVERLAY_ALPHA)
}

/// The same rung [`overlay`] takes, because a dialog floats for the same
/// reason a menu does; only the coverage differs.
#[must_use]
pub fn dialog() -> Color {
    tinted(ladder::apex(), DIALOG_ALPHA)
}

/// Measured subtler values vanish against the dim scrim: the band has to read
/// as recessed through both the backdrop blur and the card tint above it.
pub const BAND_ALPHA: f32 = 0.16;

/// A strip that is *below* the card's
/// own surface cannot be a rung (see [`scrim`]); it is the card's material
/// with light taken back out of it.
#[must_use]
pub fn band() -> Color {
    scrim(BAND_ALPHA)
}

fn tinted(tone: Color, alpha: f32) -> Color {
    tone.alpha(alpha)
}

// The flush-panel values below are zeron's tokens,
// `apps/zgx/ui/ds/themes/zeron-dark.json`.

/// Zeron's `border`, `#ffffff12`.
pub const PANEL_RULE_ALPHA: f32 = 0x12 as f32 / 255.0;
/// Zeron's `border.subtle`, `#ffffff0a`.
pub const INNER_RULE_ALPHA: f32 = 0x0a as f32 / 255.0;
pub const TEXT_SECONDARY: f32 = 0.60;
pub const TEXT_TERTIARY: f32 = 0.42;

pub const WINDOW_TRIM: f32 = 8.0;
/// Only the page rounds; everything
/// inside it is flush and square.
pub const PAGE_RADIUS: f32 = 12.0;

pub const SHELL_ALPHA: f32 = if cfg!(target_os = "macos") { 0.90 } else { 1.0 };

/// The rung under the page's ground, so the page reads as one card sitting
/// on it.
#[must_use]
pub fn window_trim() -> Color {
    tinted(ladder::frame(), SHELL_ALPHA)
}

#[must_use]
pub fn page_ground() -> Color {
    tinted(ladder::background(), SHELL_ALPHA)
}

/// A seam that drags is a gutter of
/// [`window_trim`] instead.
#[must_use]
pub fn panel_seam() -> Color {
    hairline(PANEL_RULE_ALPHA)
}

#[must_use]
pub fn inner_rule() -> Color {
    hairline(INNER_RULE_ALPHA)
}

// The wash strengths every control takes are named so the chips, the
// toggles and the rows cannot drift apart one literal at a time.

/// Zeron's `hover`, `#ffffff0d`.
pub const WASH_SUBTLE: f32 = 0x0d as f32 / 255.0;
/// Every other row of a list striped Finder's way, `#ffffff05`: under hover,
/// so a hovered or selected row still reads on a striped one.
pub const WASH_STRIPE: f32 = 0x05 as f32 / 255.0;
/// Zeron's `pressed`, `#ffffff17`.
pub const WASH_PRESSED: f32 = 0x17 as f32 / 255.0;
/// Zeron's `selection.item`, `#ffffff1a`.
pub const WASH_REST: f32 = 0x1a as f32 / 255.0;
/// Hover over an already-active control — one step above its rest, so the
/// pointer still reads on the brightest chip in the band.
pub const WASH_EMPHASIS: f32 = 0.14;

/// Hover and selection share this fill on purpose. Two different fills make a
/// hovered row and a selected row compete for the same reading, and the moment
/// the pointer rests on the selected row they have to resolve into one anyway.
/// What distinguishes selection is the ring ([`card_selected_shadows`]), which
/// is an *edge* — a different channel, so the two compose instead of fighting.
pub const SELECTION_ALPHA: f32 = WASH_REST;

/// Softer than an opaque element hover: over a translucent ground a
/// full-strength wash paints out the tint that is the point of the tier.
#[must_use]
pub fn glass_hover() -> Color {
    wash(SELECTION_ALPHA)
}

#[must_use]
pub fn card_selected_bg() -> Color {
    wash(SELECTION_ALPHA)
}

/// An inset shadow paints on top of the background and only at the edges —
/// a border with no layout cost, so selection never reflows a row. A *drop*
/// shadow is a filled rect painted BEHIND the element, and behind a
/// translucent fill it shows straight through as an opaque plate with a greyed
/// rim. Nothing may paint behind a glass chip: the card already carries
/// whatever elevation the stack needs, and selection inside it only owes the
/// edge.
///
/// A blurred ring on a near-black
/// field reads as smudge rather than outline at this size.
///
/// For a card on a plane. Inside a frosted surface use
/// [`card_selected_shadows_under`].
#[must_use]
pub fn card_selected_shadows() -> Vec<Shadow> {
    card_selected_shadows_under(0.0)
}

/// The ring for a card inside a frosted surface whose tint has `tint_alpha`
/// coverage: [`OVERLAY_ALPHA`] in a menu or popover, [`DIALOG_ALPHA`] in a
/// dialog. The ring sits under the surface's own tint, so it shows at
/// `1 - tint_alpha` of its strength.
#[must_use]
pub fn card_selected_shadows_under(tint_alpha: f32) -> Vec<Shadow> {
    vec![Shadow {
        color: hairline(0.09 * (1.0 - tint_alpha)),
        x: 0.0,
        y: 0.0,
        blur: 0.0,
        spread: 1.0,
        inset: true,
    }]
}

/// A step below [`card_selected_bg`] and from the [`ink`] family rather than
/// the wash: the cursor is a position, not a state, so it reads as a lighter
/// plate with no ring. Two rows looking selected at once is the bug this
/// distinction exists to prevent.
#[must_use]
pub fn card_cursor_bg() -> Color {
    ink(0.05)
}

/// A white *wash* and not a grey plate, which is what "raised" has to mean on
/// this tier: an opaque grey would punch a slab through the translucency, and a
/// translucent grey lands on the ground's own tone and disappears. The wash
/// lifts whatever is behind it instead, so the card reads as raised at every
/// coverage [`GLASS_ALPHA`] can take.
///
/// One value, used by every raised plate on the surface — a second card fill
/// would be a second answer to the same question.
#[must_use]
pub fn card_bg() -> Color {
    ink(0.05)
}

/// A window property, so the window's owner reads it; stated here
/// so the alpha above and the compositing that makes it visible are one
/// decision in one place.
#[must_use]
pub fn window_blurred() -> bool {
    GLASS_ALPHA < 1.0
}

#[must_use]
pub fn neutral(lightness: f32) -> Color {
    rune::oklch(lightness, 0.0, 0.0)
}

/// An oklch color in CSS notation (L 0..1, C, H in degrees), gamut-clipped.
#[must_use]
pub fn oklch(l: f32, c: f32, h_deg: f32) -> Color {
    rune::oklch(l, c, h_deg)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::lightness;

    /// Every surface function on this tier is listed. A new one that is not
    /// here has escaped the contract, so the count is asserted too.
    #[test]
    fn glass_surfaces_are_ladder_rungs_at_a_coverage() {
        let surfaces = [
            ("glass", glass(), ladder::chrome_plane(), GLASS_ALPHA),
            ("panel", panel(), ladder::background(), PANEL_ALPHA),
            ("overlay", overlay(), ladder::apex(), OVERLAY_ALPHA),
            ("dialog", dialog(), ladder::apex(), DIALOG_ALPHA),
        ];
        for (name, surface, rung, alpha) in surfaces {
            assert_eq!(surface.alpha(1.0), rung, "{name} minted its own tone");
            assert!(
                surface.r == surface.g && surface.g == surface.b,
                "{name} picked up a tint"
            );
            assert_eq!(surface.a, alpha, "{name} is not at its declared coverage");
        }
        assert_eq!(surfaces.len(), 4, "a new surface must join the guard");
    }

    #[test]
    fn the_two_floating_surfaces_share_a_rung() {
        assert_eq!(dialog().alpha(1.0), overlay().alpha(1.0));
        if BACKDROP_BLUR_SUPPORTED {
            assert_ne!(dialog().a, overlay().a);
        } else {
            assert_eq!(dialog().a, 1.0);
            assert_eq!(overlay().a, 1.0);
        }
    }

    /// Recessed paint has no rung to borrow (there is nothing below the
    /// ground), so it must come from the one family that subtracts light.
    #[test]
    fn recessed_paint_is_the_scrim_family() {
        assert_eq!(band(), scrim(BAND_ALPHA));
        for shade in [band(), scrim(SCRIM_ALPHA), scrim(DIALOG_SCRIM_ALPHA)] {
            assert_eq!(
                lightness(shade),
                0.0,
                "a shade that is not black is not recessed"
            );
        }
    }

    #[test]
    fn hover_and_selection_share_one_fill_and_differ_only_by_the_ring() {
        assert_eq!(glass_hover(), card_selected_bg());
        assert_ne!(card_cursor_bg(), card_selected_bg());

        let ring = card_selected_shadows();
        assert_eq!(ring.len(), 1, "selection is one edge, not a stack");
        assert!(ring[0].inset, "a drop shadow paints behind a glass chip");
        assert!(ring[0].spread > 0.0, "a ring with no spread is invisible");
        assert!(ring[0].color.a > 0.0, "a transparent ring is invisible");
    }

    /// The four families are the seam a light mode is added at, so each has to
    /// stay recognisably itself: fills and edges lift, washes stop short of
    /// white, shades are black.
    #[test]
    fn the_alpha_families_stay_distinct() {
        assert_eq!(ink(0.5).alpha(1.0), Color::WHITE);
        assert_eq!(hairline(0.5).alpha(1.0), Color::WHITE);
        assert!(
            lightness(wash(0.5)) < 1.0,
            "a wash that reached white is an ink"
        );
        assert_eq!(lightness(scrim(0.5)), 0.0);
        for family in [ink(0.42), hairline(0.42), wash(0.42), scrim(0.42)] {
            assert_eq!(family.a, 0.42, "a family must not rescale its alpha");
            assert!(family.r == family.g && family.g == family.b);
        }
    }

    #[test]
    fn oklch_neutrals_are_achromatic() {
        let n = neutral(0.5);
        assert!((n.r - n.g).abs() < 1e-6 && (n.g - n.b).abs() < 1e-6);
    }

    /// The cache-invalidation token has to actually move, or every
    /// resolved-color cache downstream is silently permanent.
    #[test]
    fn invalidating_the_palette_moves_the_generation() {
        let before = generation();
        invalidate();
        assert_ne!(generation(), before);
    }
}
