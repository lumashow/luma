use rune::{El, row};

use luma_ui_base::{Borders as _, glass, radius};

pub(crate) use luma_ui_base::chip::PICKER_CHIP_PAD as FIELD_PAD;

/// A control-row height, so a chip and the field beside it share a baseline.
pub fn field() -> El {
    row()
        .center_y()
        .shrink_by(0.0)
        .h(luma_ui_base::CONTROL_HEIGHT)
        .px(FIELD_PAD)
        .clip_rounded(radius::ROW)
        .radius(radius::ROW)
        .border_all(1.0, glass::hairline(0.08))
        .fill(glass::ink(0.03))
}
