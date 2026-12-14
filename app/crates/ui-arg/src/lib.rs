//! Every widget here is designed for one consuming shape: a vertical column
//! of full-width rows, label over control. A horizontal strip of cells runs a
//! pattern's third arg off the right edge of the window, where no amount of
//! scrolling makes it a control anybody finds.
//!
//! Widgets that buffer drafts (text being typed is not a
//! value yet) keep their state in a struct the host holds, and emit only
//! committed values, so a host never sees intermediate garbage.

pub mod color;
pub mod gradient;
pub mod number;
mod paint;
pub mod preset_picker;
pub mod random;
pub mod select;
pub mod signal;
pub mod strip;

use luma_ui_base::{caption, rpx};
use rune::{El, col};

const LABEL_GAP: f32 = 6.;

/// Label over rather than beside: beside, every
/// control is as narrow as the longest label is long; over, every control
/// gets the full column, so a colour picker and a curve strip are the same
/// width and the column reads as one stack.
pub fn arg_row(label: &str, control: El) -> El {
    col()
        .items_start()
        .gap(rpx(LABEL_GAP))
        .w_full()
        .child(caption(label))
        .child(control)
}
