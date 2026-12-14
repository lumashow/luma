//! # Panes are square, floats are round
//!
//! A pane is *structure*: it tiles the window, its edges are shared with its
//! neighbours, and a rounded edge on a shared boundary leaves a notch of the
//! plane below showing through. Panes therefore stay square, and depth between
//! two of them is a seam ([`crate::ladder::trim`]) rather than a corner.
//!
//! A float is *detached*: a menu, a popover, a dialog card, a chip. Nothing is
//! tiled against it, so its outline is its own — and a rounded outline is what
//! says "this is a separate object sitting on top" without spending a shadow.
//!
//! # Mixed corners
//!
//! When something is a float on some edges and a pane on others — a header
//! strip fused to the top of a card, a rail welded to a card's left edge — the
//! **free** edges round and the **meeting** edges stay sharp. A strip inside a
//! [`MODAL`] card rounds its two outer corners to [`MODAL`] and leaves the two
//! that touch the card's body at zero. Never round a meeting edge "a little";
//! the pair of surfaces has one boundary and it is either a corner or a seam.
//!
//! # The ladder
//!
//! A new corner picks a step rather than inventing a number. They ascend with
//! the size of the thing: a key cap is smaller than a button, a button smaller
//! than a row, a row smaller than the card it sits in.

pub const CHIP: f32 = 4.0;

pub const CAP: f32 = 5.0;

/// Comet's `CONTROL_RADIUS`.
pub const CONTROL: f32 = 6.0;

pub const ROW: f32 = 8.0;

/// Comet's `PANEL_RADIUS`.
pub const PANEL: f32 = 10.0;

/// Comet's popover `CARD_RADIUS`.
pub const CARD: f32 = 12.0;

/// Two steps above [`ROW`] so a full-bleed row inside the card still reads
/// as nested rather than flush.
pub const MODAL: f32 = 14.0;

pub const BUBBLE: f32 = 16.0;

/// Half the composer plate's 52px rest height, so the one control the eye
/// lands on reads as a pill rather than as a card.
pub const PILL: f32 = 26.0;

pub const LADDER: &[f32] = &[CHIP, CAP, CONTROL, ROW, PANEL, CARD, MODAL, BUBBLE, PILL];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ladder_ascends_without_repeating_a_step() {
        for pair in LADDER.windows(2) {
            assert!(pair[0] < pair[1], "{pair:?} is out of order or duplicated");
        }
    }
}
