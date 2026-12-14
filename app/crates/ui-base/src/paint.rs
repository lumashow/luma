//! A screen that paints its own surface — the pattern graph, the track
//! timeline — places its lines itself. The face, the weight and the leading
//! are three easy things to get subtly wrong, and getting them wrong
//! differently on two canvases is how one screen ends up in a different face
//! from the next. So they live here once, beside [`crate::fonts`].
//!
//! Rune draws text only as elements, so a canvas line is an absolutely placed
//! text element; put it in the canvas's own element, after the painted shape.

use rune::{Color, El, TextStyle, text};

use crate::fonts;

/// Leading, as a multiple of the font size.
pub const LINE_HEIGHT: f32 = 1.3;

/// Where a line's box starts, given the baseline a canvas 2D context would
/// have drawn it on: the baseline walks back up by this many font sizes.
///
/// One ratio for every size rather than a metric read from the font: the
/// callers' baseline positions are hand-tuned round numbers, so matching the
/// face's exact ascent would be false precision.
pub const ASCENT: f32 = 0.8;

pub fn style(font_size: f32, weight: f32) -> TextStyle {
    TextStyle::new(font_size, weight).lh(font_size * LINE_HEIGHT)
}

pub fn style_mono(font_size: f32, weight: f32) -> TextStyle {
    style(font_size, weight).family(fonts::MONO)
}

pub fn width(text: &str, style: TextStyle) -> f32 {
    rune::text::advance(text, style)
}

/// One line with its top-left at `at`, in the canvas element's own points.
pub fn line(at: [f32; 2], words: impl Into<String>, style: TextStyle, color: Color) -> El {
    text(words)
        .nowrap()
        .font(style)
        .color(color)
        .absolute(at[0], at[1])
}
