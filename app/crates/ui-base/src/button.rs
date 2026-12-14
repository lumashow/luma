//! Shared action buttons use the Comet-style chip on every app surface.
//! Keep labels in their supplied case; do not recreate the old square,
//! bordered, uppercase button style.

use rune::{Color, Cursor, El, Tx, row};

use crate::chip::{PICKER_CHIP_PAD, chip_label, chip_plate};
use crate::icons::IconName;
use crate::{CONTROL_HEIGHT, glass, instant_paint, ladder, radius, rpx};

/// A word rather than a `bool` because the flag reads backwards from every
/// other control's state bit in this crate — `pressed`, `checked`, `selected`
/// are all "on", `disabled` is "off" — so a bare `button("Back", false)`
/// gave a reader nothing to bind the `false` to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Enabled {
    Yes,
    No,
}

impl From<bool> for Enabled {
    fn from(enabled: bool) -> Self {
        if enabled { Self::Yes } else { Self::No }
    }
}

/// A control knows whether it is enabled, so the caller attaches
/// its press handler whatever the state and a disabled control drops it. Rune
/// would still run a handler on an element marked `disabled`.
pub struct Control {
    el: El,
    enabled: Enabled,
}

impl Control {
    pub fn new(el: El, enabled: Enabled) -> Self {
        let el = match enabled {
            Enabled::Yes => el,
            Enabled::No => el.disabled(true),
        };
        Self { el, enabled }
    }

    pub fn enabled(&self) -> Enabled {
        self.enabled
    }

    #[cfg_attr(debug_assertions, track_caller)]
    pub fn key(self, key: impl Into<String>) -> Self {
        self.map(|el| el.key(key))
    }

    pub fn map(self, f: impl FnOnce(El) -> El) -> Self {
        Self {
            el: f(self.el),
            enabled: self.enabled,
        }
    }

    pub fn on_press<S: 'static>(self, f: impl Fn(&mut S) + 'static) -> Self {
        match self.enabled {
            Enabled::Yes => self.map(|el| el.on_press(f)),
            Enabled::No => self,
        }
    }

    pub fn on_press_tx<S: 'static>(self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        match self.enabled {
            Enabled::Yes => self.map(|el| el.on_press_tx(f)),
            Enabled::No => self,
        }
    }

    pub fn el(self) -> El {
        self.el
    }
}

impl From<Control> for El {
    fn from(control: Control) -> El {
        control.el
    }
}

pub fn button(label: &str, enabled: Enabled) -> Control {
    let mut el = chip_plate(enabled)
        .justify_center()
        .px(rpx(PICKER_CHIP_PAD));
    el = match enabled {
        // Rune draws a focus ring by default; this control draws none.
        Enabled::Yes => el.focusable(true).no_focus_ring(),
        Enabled::No => el.opacity(ladder::DISABLED_OPACITY),
    };
    if !label.is_empty() {
        el = el.label(label).child(chip_label(label));
    }
    Control::new(el, enabled)
}

const ICON: f32 = 14.;

/// Nothing is painted at rest, so a row of these reads as chrome.
pub fn icon_button(icon: IconName, enabled: Enabled) -> Control {
    Control::new(icon_plate(icon, false, enabled), enabled)
}

/// While `active`, the toggle keeps the
/// wash a selected tab chip has, so a panel toggle shows whether its panel is
/// open.
pub fn icon_toggle(icon: IconName, active: bool) -> El {
    icon_plate(icon, active, Enabled::Yes)
}

/// The ink on the plate takes [`toggle_ink`], which follows this plate's hover.
pub fn toggle_paint(el: El, active: bool) -> El {
    let el = if active {
        el.fill(glass::wash(glass::WASH_REST))
    } else {
        el.fill(glass::wash(0.0))
    };
    instant_paint(el)
        .hover_group_pointer()
        .hover_fill(glass::wash(if active {
            glass::WASH_EMPHASIS
        } else {
            glass::WASH_SUBTLE
        }))
}

pub fn toggle_ink(el: El, active: bool) -> El {
    el.color(toggle_rest_ink(active))
        .group_color(glass::ink(if active { 0.92 } else { 0.90 }))
}

fn toggle_rest_ink(active: bool) -> Color {
    glass::ink(if active { 0.92 } else { 0.55 })
}

fn icon_plate(icon: IconName, active: bool, enabled: Enabled) -> El {
    let plate = row()
        .size(rpx(CONTROL_HEIGHT), rpx(CONTROL_HEIGHT))
        .radius(rpx(radius::CONTROL))
        .items_center()
        .justify_center();
    let glyph = icon.el(rpx(ICON));
    match enabled {
        Enabled::Yes => {
            toggle_paint(plate.cursor(Cursor::Pointer), active).child(toggle_ink(glyph, active))
        }
        Enabled::No => plate
            .opacity(ladder::DISABLED_OPACITY)
            .child(glyph.color(toggle_rest_ink(false))),
    }
}
