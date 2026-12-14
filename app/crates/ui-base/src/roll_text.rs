//! The roll follows Scritto's `<scritto-text>`: the changed middle of
//! a label rolls, glyph by glyph, over 550 ms with a 30% stagger. Rune's kit
//! has the same gesture as `RollingText`, so the label is that, at Scritto's
//! duration.

use std::cell::LazyCell;

use rune::{Color, El, TextStyle};
use rune_kit::{Cascade, Kit, RollingText};

/// Scritto's default roll duration, in seconds.
const DURATION: f32 = 0.55;

thread_local! {
    /// `build` reads only defaults the call below overrides, so one kit
    /// serves every label.
    static KIT: LazyCell<Kit> = LazyCell::new(|| Kit::neutral(true));
}

/// The label for `key`: plain at rest, rolling for a moment after `text`
/// changes. The first sight of a key never rolls.
pub fn roll_text(
    key: impl Into<String>,
    text: impl Into<String>,
    style: TextStyle,
    color: Color,
    reduced: bool,
) -> El {
    let label = RollingText::new(key, text)
        .font(style)
        .color(color)
        .duration(DURATION)
        .cascade(Cascade::Start)
        .reduced_motion(reduced);
    KIT.with(|kit| label.build(kit))
}
