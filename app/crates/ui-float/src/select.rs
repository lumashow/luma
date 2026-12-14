//! The open/closed decision stays with whoever already owns the screen's state
//! instead of a second, hidden store inside the design system.

use rune::{Color, El, col, row, text};

use crate::float::{self, RowState};
use luma_ui_base::icons::IconName;
use luma_ui_base::{fonts, ladder, rpx};

pub fn chevron(color: Color) -> El {
    IconName::ChevronDown.el(rpx(12.0)).color(color)
}

/// The trigger's width is invariant across label changes; that is the point.
///
/// The tier supplies `shell` (its own box) and `pad` (the inset the rows sit
/// at); this owns only the stacking, so a second tier cannot acquire a second
/// sizing rule.
pub fn ghost_stack(
    shell: El,
    visible: String,
    rows: Vec<String>,
    pad: f32,
    chevron_color: Color,
) -> El {
    let line = move |words: String| {
        row()
            .items_center()
            .justify_between()
            .gap(rpx(8.0))
            .child(float::chip_label(words))
            .child(chevron(chevron_color))
    };
    shell
        .child(
            col()
                .opacity(0.0)
                .a11y_hidden()
                .mx(rpx(pad))
                .children(rows.into_iter().map(line)),
        )
        .child(
            row()
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .px(rpx(pad))
                .items_center()
                .child(line(visible).grow(1.0)),
        )
}

/// One row of an open select menu: the label, sentence-cased here so no caller
/// keeps a parallel display list, and the check on the chosen row (a hole
/// otherwise, so a label does not shift when the selection moves to it). Rows
/// that are *code* use [`float::menu_row`] directly and stay lowercase. The
/// label is the row's key; a surface that floats two
/// menus with identical rows at once builds its own rows with its own keys.
pub fn luma_select_item(label: &str, state: RowState) -> El {
    float::menu_row(state, label)
        .justify_between()
        .child(
            text(sentence_case(label))
                .font(fonts::sans(rpx(13.0), fonts::REGULAR))
                .color(ladder::foreground()),
        )
        .child(float::check(state == RowState::Selected))
}

pub fn sentence_case(label: &str) -> String {
    let mut chars = label.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}
