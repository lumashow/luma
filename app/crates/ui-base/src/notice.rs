//! Failures are rare — most are bugs — so they do not get a red block inside
//! the panel they happened in. An action that did not land is one line in the
//! status bar (the app's `failure` module); the few things a person has to
//! fix where they are typing, a wrong sign-in code or a name already taken,
//! are this same line under the field. The words are the caller's, written
//! for the person: what did not happen, never a command name or a server's
//! error text, which go to the log.

use rune::{El, el, row, text};

use crate::node::{AgentNode as _, Role};
use crate::{fonts, glass, ladder, rpx};

/// The mark ahead of a notice: a small dot in the attention hue, so the line
/// reads as "worth a look" without the words themselves turning red.
pub fn mark() -> El {
    el().size(rpx(6.), rpx(6.))
        .radius(rpx(3.))
        .fill(ladder::status_warn())
}

pub fn line(words: impl Into<String>) -> El {
    let words = words.into();
    row()
        .items_center()
        .gap(rpx(6.))
        .child(mark())
        .child(
            text(words.clone())
                .wrap()
                .shrink()
                .min_w(0.)
                .font(fonts::sans(rpx(12.), fonts::REGULAR))
                .color(glass::ink(glass::TEXT_SECONDARY)),
        )
        .agent_node(Role::Text, words)
}
