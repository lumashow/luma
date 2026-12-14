//! Under reduced motion a float, dialog or menu is there whole the frame it
//! opens and gone the frame it closes, and a card takes its new size at once.
//! Rune's own reduced motion still fades presence briefly, so every
//! transition here asks first.

use rune::{El, Spring, Transition};

fn on() -> bool {
    luma_ui_base::runtime::Runtime::with(|runtime| runtime.reduced_motion)
}

pub(crate) fn transition(transition: Transition) -> Transition {
    if on() { Transition::none() } else { transition }
}

pub(crate) fn spring(spring: Spring) -> Spring {
    if on() { Spring::NONE } else { spring }
}

/// Under reduced motion Rune still gives an element with no transition of its
/// own a brief entrance fade (measured in the float lab: a dialog's morph card
/// at 0.07, 0.29, 0.60, 0.86 over its first four frames while the host card
/// beside it was whole), so a surface's own subtree mounts whole.
pub(crate) fn entrances(el: El) -> El {
    if on() { el.instant_entrances() } else { el }
}
