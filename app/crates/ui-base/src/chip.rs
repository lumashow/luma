//! These live below the float tier so a button
//! does not depend upward on it.
//!
//! Rune does not cascade text style from a box to the text inside it,
//! so a plate and the words on it are two calls: [`chip_plate`] for the
//! box, [`chip_label`] for each word on it.

use rune::{Cursor, El, row, text};

use crate::{CONTROL_HEIGHT, Enabled, fonts, glass, instant_paint, ladder, radius, rpx};

/// Comet's `rpx(10)` on its picker chips — and, through the float tier's
/// field, on every other control in the row, so a value in a chip and a value
/// in a field are inset by the same amount and their text lines up.
pub const PICKER_CHIP_PAD: f32 = 10.0;

/// Padding is left off because a picker
/// chip's ghost stack applies its own inset to two overlapping layers, and a
/// plate that already carried it would inset them twice.
pub fn chip_plate(enabled: Enabled) -> El {
    let plate = instant_paint(row())
        .items_center()
        .gap(rpx(6.0))
        .h(rpx(CONTROL_HEIGHT))
        .radius(rpx(radius::CONTROL))
        .fill(glass::wash(glass::WASH_PRESSED));
    match enabled {
        // Pointer only: a control lights on hover and shows nothing for
        // keyboard focus, where Rune's hover group also follows focus.
        Enabled::Yes => plate
            .hover_group_pointer()
            .hover_fill(glass::wash(glass::WASH_REST))
            .cursor(Cursor::Pointer),
        Enabled::No => plate,
    }
}

pub fn chip_label(label: impl Into<String>) -> El {
    text(label)
        .font(fonts::sans(rpx(12.0), fonts::MEDIUM))
        .color(ladder::foreground_alpha(0.9))
        .group_color(ladder::foreground())
}

/// One step under body text and muted with it, so it reads as chrome.
pub fn label(words: impl Into<String>) -> El {
    text(words)
        .font(fonts::sans(rpx(11.0), fonts::MEDIUM))
        .color(ladder::foreground_alpha(0.55))
}
