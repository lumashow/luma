//! Neither the caption nor the empty-state plate is screen-local. A restyled
//! label or a restyled empty state that only landed on four screens out of
//! five would be two design systems, which is the thing this crate exists to
//! prevent.

use rune::{Color, El, row, text};

use crate::node::{AgentNode as _, Role};
use crate::{chip, fonts, rpx};

/// A caption is read, never pressed, so its words are its automation label.
pub fn caption(label: impl Into<String>) -> El {
    let label = label.into();
    chip::label(label.clone()).agent_node(Role::Text, label)
}

/// The whole body when there is nothing to list: one centred line that says
/// so, named so a script can read the reason instead of inferring it from an
/// empty node list.
///
/// `color` is how much the reason weighs — [`crate::ladder::muted_foreground`]
/// for "loading" or "nothing here", [`crate::ladder::danger`] for a failure.
pub fn plate(message: impl Into<String>, color: Color) -> El {
    let message = message.into();
    row()
        .grow(1.0)
        .items_center()
        .justify_center()
        .child(
            text(message.clone())
                .font(fonts::sans(rpx(12.), fonts::REGULAR))
                .color(color),
        )
        .agent_node(Role::Text, message)
}
