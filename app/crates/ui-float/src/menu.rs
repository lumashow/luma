//! A builder and not a free function because a context menu holds a list of
//! rows that each carry an action, a tone and an enablement; handing callers
//! the pieces is how two menus ended up with two spellings of a destructive
//! row. Open state stays the caller's: the screen already knows which row was
//! right-clicked, and a second store inside the widget is how two menus end
//! up open at once.
//!
//! Choosing a row closes the menu, here rather than in each item's closure:
//! left to callers it was a step none of three remembered, and because a press
//! outside is swallowed to dismiss, the first click after choosing went
//! nowhere at all.

use std::rc::Rc;

use rune::{El, Tx, text};

use crate::float::{self, Dismiss, RowState};
use luma_ui_base::node::{AgentNode as _, Label, Role};
use luma_ui_base::{fonts, ladder, rpx};

/// Two tones and no more: every other distinction a row could want to draw
/// (unavailable, checked) is already a state rather than a tone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Normal,
    /// Only the *word* is danger-coloured; the row keeps the one hover wash
    /// every floating row has, because a second hover fill would be a second
    /// hover mechanism.
    Destructive,
}

type Act<S> = Rc<dyn Fn(&mut S, &mut Tx)>;

enum Entry<S> {
    Item {
        label: Label,
        tone: Tone,
        act: Act<S>,
    },
    Separator,
}

#[must_use]
pub struct ContextMenu<S> {
    id: String,
    at: (f32, f32),
    entries: Vec<Entry<S>>,
}

impl<S: 'static> ContextMenu<S> {
    /// `id` must be unique app-wide and stable across frames: it keys the
    /// float and prefixes every row's key.
    pub fn new(id: impl Into<String>, at: (f32, f32)) -> Self {
        Self {
            id: id.into(),
            at,
            entries: Vec::new(),
        }
    }

    pub fn item(self, label: impl Into<Label>, act: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.push(label, Tone::Normal, act)
    }

    pub fn destructive(
        self,
        label: impl Into<Label>,
        act: impl Fn(&mut S, &mut Tx) + 'static,
    ) -> Self {
        self.push(label, Tone::Destructive, act)
    }

    pub fn separator(mut self) -> Self {
        self.entries.push(Entry::Separator);
        self
    }

    fn push(
        mut self,
        label: impl Into<Label>,
        tone: Tone,
        act: impl Fn(&mut S, &mut Tx) + 'static,
    ) -> Self {
        self.entries.push(Entry::Item {
            label: label.into(),
            tone,
            act: Rc::new(act),
        });
        self
    }

    /// The float, for [`float::mount`].
    pub fn render(self, dismiss: impl Fn(&mut S, &mut Tx) + 'static) -> El {
        let Self { id, at, entries } = self;
        let dismiss: Act<S> = Rc::new(dismiss);
        let mut card = float::popover_card().min_w(rpx(MIN_WIDTH));
        let mut pending_separator = false;
        let mut drawn = 0usize;
        for entry in entries {
            match entry {
                // Held rather than drawn: a separator is only real once
                // something follows it.
                Entry::Separator => pending_separator = drawn > 0,
                Entry::Item { label, tone, act } => {
                    if std::mem::take(&mut pending_separator) {
                        card = card.child(float::divider().my(rpx(2.0)));
                    }
                    drawn += 1;
                    card = card.child(row(&id, label, tone, act, dismiss.clone()));
                }
            }
        }
        let close = dismiss.clone();
        float::anchored_at(
            id,
            at,
            Dismiss::on_press_out(move |s: &mut S, tx: &mut Tx| close(s, tx)),
            card.agent_node(Role::Card, MENU_LABEL),
        )
    }
}

/// One spelling, so a script asserts a menu is up the same way wherever it
/// was opened.
pub const MENU_LABEL: &str = "Context menu";

/// Wide enough that a two-word verb is not a sliver, narrow enough that a menu
/// of one row does not read as a panel.
const MIN_WIDTH: f32 = 176.0;

fn row<S: 'static>(menu: &str, label: Label, tone: Tone, act: Act<S>, close: Act<S>) -> El {
    let color = match tone {
        Tone::Normal => ladder::foreground(),
        Tone::Destructive => ladder::danger(),
    };
    float::menu_row(RowState::Rest, format!("{menu}:{}", label.text()))
        .child(
            text(label.text())
                .font(fonts::sans(rpx(13.0), fonts::REGULAR))
                .color(color)
                .grow(1.0)
                .shrink(),
        )
        .on_press_tx(move |s: &mut S, tx| {
            act(s, tx);
            close(s, tx);
        })
        .agent_node(Role::Button, label)
}
