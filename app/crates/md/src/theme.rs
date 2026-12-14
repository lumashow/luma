//! Adapted from zeron (MIT, © 2026 Wing) — crates/ui/src/theme.rs
//!
//! The primitives under these roles live in [`luma_ui_base::glass`], because
//! the shell's chrome paints with the same tier and one palette cannot have
//! two homes.
//!
//! Motto, kept from the source: **numbers drive layout, colors are paint.**
//! Every layout constant in this crate is a plain number and none of them
//! depend on which color is painted.

use luma_ui_base::color::{ColorExt, hsla, to_srgb};
use luma_ui_base::{fonts, ladder};
use rune::{Color, Family};

pub use luma_ui_base::glass::{
    GLASS_ALPHA, SCRIM_ALPHA, card_bg, generation as glass_generation, glass, glass_hover,
    hairline, ink, neutral, oklch, overlay, panel, panel_opaque, scrim, wash,
};

use crate::syntax::TokenKind;

/// A separate struct from [`Theme`] because these are the only tokens with a
/// *lookup* — [`Self::color`] is the whole seam between the lexer's closed
/// vocabulary and the palette, and it is the reason no other file in the crate
/// needs to know either half.
///
/// Hues are zeron's: indigo / emerald / amber / pink at 72% of their nominal
/// saturation, which is what keeps six tones on a near-black ground from
/// reading as six highlighter pens.
#[derive(Debug, Clone, PartialEq)]
pub struct SyntaxPalette {
    pub comment: Color,
    pub keyword: Color,
    pub string: Color,
    pub number: Color,
    pub constant: Color,
    pub type_name: Color,
    pub function: Color,
    pub property: Color,
    pub plain: Color,
}

impl SyntaxPalette {
    #[must_use]
    pub fn color(&self, kind: TokenKind) -> Color {
        match kind {
            TokenKind::Comment => self.comment,
            TokenKind::Keyword => self.keyword,
            TokenKind::String => self.string,
            TokenKind::Number => self.number,
            TokenKind::Constant => self.constant,
            TokenKind::Type => self.type_name,
            TokenKind::Function => self.function,
            TokenKind::Property => self.property,
            TokenKind::Plain => self.plain,
        }
    }

    #[must_use]
    pub fn dark() -> Self {
        let tone = |color: Color| desaturate(color, 0.72);
        let indigo = tone(oklch(0.673, 0.182, 276.935));
        let emerald = tone(oklch(0.765, 0.177, 163.223));
        let amber = tone(oklch(0.828, 0.189, 84.429));
        let pink = tone(oklch(0.718, 0.202, 349.761));
        Self {
            comment: neutral(0.60),
            keyword: indigo,
            string: emerald,
            number: amber,
            constant: emerald,
            type_name: amber,
            function: pink,
            property: amber,
            plain: neutral(0.86),
        }
    }
}

/// Scales the HSL saturation of the sRGB
/// encoding, which is what the zeron palette was tuned in.
fn desaturate(color: Color, factor: f32) -> Color {
    let [r, g, b, a] = to_srgb(color);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) / 2.0;
    if max == min {
        return color;
    }
    let d = max - min;
    let s = if l > 0.5 {
        d / (2.0 - max - min)
    } else {
        d / (max + min)
    };
    let h = if max == r {
        (g - b) / d + if g < b { 6.0 } else { 0.0 }
    } else if max == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    } / 6.0;
    hsla(h, s * factor, l, a)
}

/// A struct rather than free functions for the *palette* — a token is a design
/// decision with a name, and a call site that reaches for `oklch(…)` directly
/// has minted a second palette.
#[derive(Debug, Clone, PartialEq)]
pub struct Theme {
    pub bg: Color,
    pub border: Color,
    pub border_strong: Color,
    /// The chat does not get a body colour of its own.
    pub text: Color,
    /// Its own value rather than the ladder's `muted_foreground`: a recessive
    /// grey is calibrated against the ground it sits on, and this tier's
    /// ground is four rungs deeper than the instrument panel's. The ladder's
    /// `#777` would fall under 3:1 here.
    pub text_muted: Color,
    /// See [`Self::text_muted`] on why this tier carries its own recessive
    /// rungs.
    pub text_faint: Color,
    /// Opaque, and the ladder's deepest rung: a translucent ink would show the plate through
    /// the glyph.
    pub knockout: Color,
    pub input_bg: Color,
    pub accent: Color,
    pub danger: Color,
    pub warning: Color,
    pub success: Color,
    pub code_text: Color,
    pub code_wash: Color,
    /// Paint only: a block with no highlighter, or in a language the lexer
    /// does not know, paints entirely in [`Self::code_text`] at exactly the
    /// same size and metrics.
    pub syntax: SyntaxPalette,
    /// Luma's own face, not zeron's Geist — the fonts are separately licensed
    /// and this port does not carry them.
    pub font_sans: Family,
    pub font_mono: Family,
}

impl Theme {
    /// Surfaces come from [`luma_ui_base::glass`], which is the grey ladder at
    /// a coverage — this palette names *roles*, it does not mint tones for
    /// them.
    #[must_use]
    pub fn dark() -> Self {
        Self {
            bg: panel(),
            border: hairline(0.08),
            border_strong: hairline(0.14),
            text: ladder::foreground(),
            text_muted: neutral(0.708),
            text_faint: neutral(0.556),
            knockout: ladder::background(),
            input_bg: ink(0.03),
            accent: oklch(0.673, 0.182, 276.935),
            danger: oklch(0.704, 0.191, 22.216),
            warning: oklch(0.828, 0.189, 84.429),
            success: oklch(0.765, 0.177, 163.223),
            code_text: oklch(0.811, 0.111, 293.571),
            code_wash: oklch(0.702, 0.183, 293.541).opacity(0.12),
            syntax: SyntaxPalette::dark(),
            font_sans: fonts::FAMILY,
            font_mono: fonts::CODE,
        }
    }
}

impl Default for Theme {
    fn default() -> Self {
        Self::dark()
    }
}
