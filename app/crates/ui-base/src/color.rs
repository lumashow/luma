//! Colours are written sRGB-encoded (`rgb(0x181818)`, `hsla(…)`); a Rune
//! [`Color`] is linear light. Every constant written that way goes
//! through these.

use rune::Color;
use rune::color::{srgb_decode, srgb_encode};

/// `0xRRGGBB`, sRGB-encoded.
pub fn rgb(hex: u32) -> Color {
    let [_, r, g, b] = hex.to_be_bytes();
    srgb(r, g, b, 1.0)
}

/// `0xRRGGBBAA`, sRGB-encoded with straight alpha.
pub fn rgba(hex: u32) -> Color {
    let [r, g, b, a] = hex.to_be_bytes();
    srgb(r, g, b, f32::from(a) / 255.0)
}

fn srgb(r: u8, g: u8, b: u8, a: f32) -> Color {
    let lin = |c: u8| srgb_decode(f32::from(c) / 255.0);
    Color {
        r: lin(r),
        g: lin(g),
        b: lin(b),
        a,
    }
}

/// Every component 0..1, hue included, in sRGB.
pub fn hsla(h: f32, s: f32, l: f32, a: f32) -> Color {
    let [r, g, b] = hsl_to_srgb(h, s, l);
    Color {
        r: srgb_decode(r),
        g: srgb_decode(g),
        b: srgb_decode(b),
        a,
    }
}

pub fn to_srgb(color: Color) -> [f32; 4] {
    [
        srgb_encode(color.r),
        srgb_encode(color.g),
        srgb_encode(color.b),
        color.a,
    ]
}

/// `color`'s HSL lightness.
pub fn lightness(color: Color) -> f32 {
    let [r, g, b, _] = to_srgb(color);
    (r.max(g).max(b) + r.min(g).min(b)) / 2.0
}

fn hsl_to_srgb(h: f32, s: f32, l: f32) -> [f32; 3] {
    if s <= 0.0 {
        return [l, l, l];
    }
    let q = if l < 0.5 {
        l * (1.0 + s)
    } else {
        l + s - l * s
    };
    let p = 2.0 * l - q;
    let channel = |t: f32| {
        let t = t.rem_euclid(1.0);
        if t < 1.0 / 6.0 {
            p + (q - p) * 6.0 * t
        } else if t < 0.5 {
            q
        } else if t < 2.0 / 3.0 {
            p + (q - p) * (2.0 / 3.0 - t) * 6.0
        } else {
            p
        }
    };
    [channel(h + 1.0 / 3.0), channel(h), channel(h - 1.0 / 3.0)]
}

pub trait ColorExt {
    /// Multiplies the alpha, where [`Color::alpha`]
    /// replaces it.
    fn opacity(self, factor: f32) -> Color;
}

impl ColorExt for Color {
    fn opacity(self, factor: f32) -> Color {
        Color {
            a: self.a * factor,
            ..self
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_round_trips_through_linear_light() {
        let [r, g, b, a] = to_srgb(rgba(0x619ec980));
        let byte = |c: f32| (c * 255.0).round() as u32;
        assert_eq!((byte(r), byte(g), byte(b)), (0x61, 0x9e, 0xc9));
        assert!((a - 128.0 / 255.0).abs() < 1e-6);
    }

    #[test]
    fn hsla_matches_rgb_for_a_primary() {
        let red = hsla(0.0, 1.0, 0.5, 1.0);
        assert!((red.r - 1.0).abs() < 1e-5 && red.g.abs() < 1e-5 && red.b.abs() < 1e-5);
        let grey = hsla(0.3, 0.0, 0.5, 1.0);
        assert!(grey.r == grey.g && grey.g == grey.b);
    }
}
