//! # The wire encodes the mode in alpha; the API does not
//!
//! A stored color arg is `(rgb, a)` where the alpha channel carries the
//! *mode*: `a ≤ 0` inherit, `a ≥ 1` override, anything between is a mix whose
//! amount is the alpha itself. That encoding is confined to
//! [`ColorArg::decode`] / [`ColorArg::encode`], so no widget, host or test
//! compares an alpha against a threshold. `encode` clamps a degenerate mix
//! amount back into the open interval rather than letting it silently change
//! mode on the wire.
//!
//! # Chromaticity is working state, not value
//!
//! A light at level zero has no chromaticity. A picker that re-derived it
//! from the rgb each frame would jump to white the moment the level reached
//! zero, so the editor keeps the working [`Chroma`] across edits. An
//! external `set_value` resyncs it, accepting that loss: the host is telling
//! us the value changed under us.
//!
//! # Colors are light, in linear Rec. 2020
//!
//! An rgb here is a light color in the pattern engine's working space:
//! linear Rec. 2020, each channel `0..=1` ([`luma_patterns::color_space`]).
//! The hue picker uses display sRGB. Wide-gamut colors open in the CIE 1931
//! xy diagram with a level strip. Its triangle covers Rec. 2020 so every color
//! is reachable, including the deep reds, greens and cyans sRGB cannot show.
//! The level is the peak channel, encoded with the sRGB transfer curve so its
//! steps look even. Hex stays sRGB, the form people
//! know: a color outside sRGB shows the hex of the nearest sRGB color and says
//! so, and a typed hex is an sRGB color.

mod editor;
mod picker;

pub use editor::{ColorArgEditor, ColorEditorView};
pub use picker::luma_xy_picker;

use luma_patterns::color_space;
use rune::Color;

use crate::number::DraftValue;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ColorMode {
    /// This arg's rgb is retained but dormant.
    Inherit,
    Override,
    /// Exclusive `0..1` on the wire; [`ColorArg::encode`] holds that boundary.
    Mix(f32),
}

/// The rgb is meaningful in every mode: switching inherit → override must
/// restore the color that was there before.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColorArg {
    pub rgb: [f32; 3],
    pub mode: ColorMode,
}

const MIX_DEFAULT: f32 = 0.5;

/// One 8-bit step: the closest a mix may sit to either mode boundary.
const MIX_MARGIN: f32 = 1. / 255.;

impl ColorArg {
    #[must_use]
    pub fn decode(rgb: [f32; 3], alpha: f32) -> Self {
        let mode = if alpha <= 0. {
            ColorMode::Inherit
        } else if alpha >= 1. {
            ColorMode::Override
        } else {
            ColorMode::Mix(alpha)
        };
        Self { rgb, mode }
    }

    /// An out-of-range mix amount may lose precision, never its mode.
    #[must_use]
    pub fn encode(&self) -> ([f32; 3], f32) {
        let alpha = match self.mode {
            ColorMode::Inherit => 0.,
            ColorMode::Override => 1.,
            ColorMode::Mix(amount) => amount.clamp(MIX_MARGIN, 1. - MIX_MARGIN),
        };
        (self.rgb, alpha)
    }

    /// Entering mix keeps a previous mix amount and otherwise starts at 0.5:
    /// the reference's `setColorMode` semantics.
    #[must_use]
    pub fn with_mode(&self, index: usize) -> Self {
        let mode = match index {
            0 => ColorMode::Inherit,
            1 => ColorMode::Override,
            _ => ColorMode::Mix(match self.mode {
                ColorMode::Mix(amount) => amount,
                _ => MIX_DEFAULT,
            }),
        };
        Self { mode, ..*self }
    }
}

/// In [`ColorArg::with_mode`]'s index order.
pub(crate) const MODES: [&str; 3] = ["Inherit", "Override", "Mix"];

pub(crate) fn mode_index(mode: ColorMode) -> usize {
    match mode {
        ColorMode::Inherit => 0,
        ColorMode::Override => 1,
        ColorMode::Mix(_) => 2,
    }
}

/// A light as the picker holds it: its CIE 1931 chromaticity, and its
/// level, the peak channel encoded with the sRGB transfer curve.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Chroma {
    pub xy: [f64; 2],
    pub level: f32,
}

impl Chroma {
    /// Black has no chromaticity of its own, and takes white's.
    #[must_use]
    pub fn of_light(light: [f32; 3]) -> Self {
        let light = light.map(f64::from);
        let peak = light.iter().copied().fold(0., f64::max);
        Self {
            xy: color_space::Gamut::REC2020
                .chromaticity(light)
                .unwrap_or(color_space::D65),
            level: color_space::srgb_encode(peak) as f32,
        }
    }

    #[must_use]
    pub fn light(self) -> [f32; 3] {
        let full = color_space::brightest(self.xy).unwrap_or([1.; 3]);
        let peak = color_space::srgb_decode(f64::from(self.level));
        full.map(|v| (v * peak) as f32)
    }
}

/// A light color with an opacity. `rgb` is linear Rec. 2020, each channel
/// `0..=1`. It is never a screen color; paint it through [`Light::display`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Light {
    pub rgb: [f32; 3],
    pub a: f32,
}

impl Light {
    pub const WHITE: Self = Self {
        rgb: [1.; 3],
        a: 1.,
    };
    pub const BLACK: Self = Self {
        rgb: [0.; 3],
        a: 1.,
    };

    #[must_use]
    pub fn opaque(rgb: [f64; 3]) -> Self {
        Self {
            rgb: rgb.map(|v| v as f32),
            a: 1.,
        }
    }

    /// The color on an sRGB screen, gamut-mapped when sRGB cannot show it,
    /// as Rune takes it: linear sRGB.
    #[must_use]
    pub fn display(self) -> Color {
        let [r, g, b] = self.display_srgb();
        Color {
            r: color_space::srgb_decode(f64::from(r)) as f32,
            g: color_space::srgb_decode(f64::from(g)) as f32,
            b: color_space::srgb_decode(f64::from(b)) as f32,
            a: self.a,
        }
    }

    #[must_use]
    pub fn display_srgb(self) -> [f32; 3] {
        color_space::to_display_srgb(self.rgb.map(f64::from)).map(|v| v as f32)
    }

    #[must_use]
    pub fn channels(self) -> [f64; 3] {
        self.rgb.map(f64::from)
    }
}

pub(crate) fn paint(rgb: [f32; 3], alpha: f32) -> Color {
    Light { rgb, a: alpha }.display()
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hex(pub [u8; 3]);

impl Hex {
    pub fn of_light(light: [f32; 3]) -> Self {
        let byte = |v: f64| (v.clamp(0., 1.) * 255.).round() as u8;
        Self(color_space::to_display_srgb(light.map(f64::from)).map(byte))
    }

    pub fn light(self) -> [f32; 3] {
        color_space::from_srgb(self.0.map(|v| f64::from(v) / 255.)).map(|v| v as f32)
    }
}

pub(crate) fn in_srgb(light: [f32; 3]) -> bool {
    color_space::in_srgb(light.map(f64::from))
}

impl std::fmt::Display for Hex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let [r, g, b] = self.0;
        write!(f, "#{r:02X}{g:02X}{b:02X}")
    }
}

impl DraftValue for Hex {
    fn clamp_value(self, _: Self, _: Self) -> Self {
        self
    }
    fn parse(draft: &str, _: Self, _: Self) -> Option<Self> {
        let digits = draft.trim().trim_start_matches('#');
        let digits: String = match digits.len() {
            3 => digits.chars().flat_map(|c| [c, c]).collect(),
            6 => digits.to_string(),
            _ => return None,
        };
        let byte = |at: usize| u8::from_str_radix(digits.get(at..at + 2)?, 16).ok();
        Some(Self([byte(0)?, byte(2)?, byte(4)?]))
    }
}

#[cfg(test)]
mod tests;
