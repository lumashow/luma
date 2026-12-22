use std::cell::Cell;

use luma_core::Luma;
use luma_ui::Borders as _;
use luma_ui::Enabled;
use luma_ui::icons::IconName;
use luma_ui::node::{AgentNode as _, Role as NodeRole};
use luma_ui::text_input::{self, TextInput};
use rune::{Cursor, El, col, el, row, text};

use crate::panel::Panel;
use crate::theme::{self, Theme};
use crate::{PanelKey, chat_mut};

pub const PLACEHOLDER: &str = "Do anything…";

/// `capacity` is the **compact-mode** input capacity, and it has to be a
/// layout-stable width. Never the post-flip measured width — that differs per
/// mode, so feeding it back in makes the decision depend on its own outcome.
///
/// A newline always expands: two lines have no compact layout.
#[must_use]
pub fn flip(expanded: bool, text_width: f32, capacity: f32, has_newline: bool) -> bool {
    if has_newline || capacity < theme::MIN_COMPACT_INPUT_WIDTH {
        return true;
    }
    if expanded {
        text_width >= capacity - theme::COLLAPSE_HYSTERESIS
    } else {
        text_width > capacity
    }
}

#[must_use]
pub fn total_height(content_height: f32) -> f32 {
    (content_height + theme::TEXTAREA_PAD_V).clamp(theme::TEXTAREA_MIN, theme::TEXTAREA_MAX)
        + theme::ACTIONS_ROW_HEIGHT
        + theme::PILL_BORDER_V
}

/// One button in three tenses rather than three buttons, because a turn is
/// either running or it is not — a pair that could disagree about that is a
/// state the panel must not be able to reach.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Inert,
    Send,
    /// Redirect the running turn at the next row boundary rather than queueing
    /// a second turn behind it.
    Steer,
    Stop,
}

impl Action {
    /// Waiting comments are enough to start a turn, and never take Stop's
    /// place in a running one: they are added away from the composer, so a
    /// press meant to stop the turn would send them instead.
    ///
    /// Every combination names one action, including the inert one — so the
    /// button carries no second "enabled" flag that could contradict it, and
    /// there is no "disabled while streaming" case left to get wrong.
    #[must_use]
    pub fn of(streaming: bool, typed: bool, comments: bool) -> Self {
        match (streaming, typed, comments) {
            (false, false, false) => Action::Inert,
            (false, _, _) => Action::Send,
            (true, true, _) => Action::Steer,
            (true, false, _) => Action::Stop,
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Action::Inert | Action::Send => "Send",
            Action::Steer => "Steer",
            Action::Stop => "Stop",
        }
    }
}

pub struct Composer {
    pub(crate) input: TextInput,
    /// Pictures and files that go with the draft.
    pub(crate) files: crate::attachments::Draft,
    /// A `Cell` because the decision reads layout, which only the view sees.
    expanded: Cell<bool>,
    /// An expanded pill tests the draft against the room it would have if it
    /// collapsed.
    compact_capacity: Cell<Option<(f32, f32)>>,
    /// A composer drawn early would change shape, or move to the panel's
    /// center, when the read arrived.
    shown: Cell<bool>,
}

impl Composer {
    pub fn new() -> Self {
        let mut input =
            TextInput::composer(PLACEHOLDER, theme::TEXTAREA_MAX - theme::TEXTAREA_PAD_V);
        input.set_style(input_style(&Theme::dark()));
        Self {
            input,
            files: crate::attachments::Draft::default(),
            expanded: Cell::new(false),
            compact_capacity: Cell::new(None),
            shown: Cell::new(false),
        }
    }

    pub(crate) fn place(&self, ready: bool) -> bool {
        self.shown.set(self.shown.get() || ready);
        self.shown.get()
    }

    #[must_use]
    pub fn prompt(&self) -> String {
        self.input.text().trim().to_string()
    }

    #[must_use]
    pub fn draft(&self) -> &str {
        self.input.text()
    }

    pub(crate) fn restore(&mut self, prompt: &str) {
        let draft = self.input.text().to_string();
        let text = if draft.is_empty() {
            prompt.to_string()
        } else {
            format!("{prompt}\n\n{draft}")
        };
        self.input.set_text(text);
    }

    pub fn clear(&mut self) {
        self.input.set_text("");
    }

    pub fn suggest(&mut self, prompt: &str) {
        let draft = self.input.text();
        if draft.trim().is_empty() {
            self.input.set_text(prompt);
        } else if !draft.ends_with(prompt) {
            self.input.set_text(format!("{draft}\n{prompt}"));
        }
        self.input.focus();
    }

    fn settle(&self, key: &PanelKey) -> (bool, f32) {
        let scope = key.scope();
        let text_width =
            rune::memo::layout_size(&format!("{scope}/probe")).map_or(0.0, |size| size[0]);
        let pill_w = rune::memo::layout_size(&format!("{scope}/pill")).map(|size| size[0]);
        let cluster_w =
            rune::memo::layout_size(&format!("{scope}/cluster")).map_or(0.0, |size| size[0]);
        let expanded = self.expanded.get();
        let capacity = match pill_w {
            Some(width) if width > 0.0 && cluster_w > 0.0 => {
                // Inner compact room between left padding and the pinned cluster.
                let room =
                    (width - theme::PILL_BORDER_V - theme::SPACE_LG - (cluster_w + 16.0) - 8.0)
                        .max(0.0);
                self.compact_capacity.set(Some((room, width)));
                room
            }
            _ => match self.compact_capacity.get() {
                Some((room, _)) => room,
                None => f32::MAX,
            },
        };
        let next = flip(expanded, text_width, capacity, self.input.has_newline());
        self.expanded.set(next);
        (next, cluster_w)
    }
}

pub(crate) fn field_key(key: &PanelKey) -> String {
    format!("{}/composer", key.scope())
}

fn input_style(theme: &Theme) -> text_input::Style {
    text_input::Style {
        text: theme.text,
        placeholder: theme.text_faint,
        selection: theme.accent.alpha(theme.accent.a * 0.28),
        caret: theme.text,
    }
}

pub(crate) fn view(
    s: &Luma,
    p: &Panel,
    streaming: bool,
    picker: Option<El>,
    gauge: Option<El>,
    theme: &Theme,
) -> El {
    let key = &p.key;
    let composer = &p.composer;
    let (expanded, cluster_w) = composer.settle(key);
    let value = composer.input.text().to_string();
    // A message that cannot go yet offers no send, and while a turn runs
    // offers Stop.
    let blocked = crate::attachments::blocked(p).is_some();
    let action = Action::of(
        streaming,
        !blocked && (!value.trim().is_empty() || !composer.files.is_empty()),
        !blocked && !p.comments.is_empty(),
    );

    let lens_key = key.clone();
    let event_key = key.clone();
    let paste_key = key.clone();
    let field = composer
        .input
        .view(move |s: &mut Luma| {
            let chat = chat_mut(s);
            if chat.panels.contains_key(&lens_key) {
                &mut chat
                    .panels
                    .get_mut(&lens_key)
                    .expect("checked")
                    .composer
                    .input
            } else {
                &mut chat.orphan_input
            }
        })
        .key(field_key(key))
        .on_paste(move |s: &mut Luma, content, tx| {
            crate::attachments::paste(s, &paste_key, content, tx)
        })
        .on_event(move |s: &mut Luma, event, tx| match event {
            text_input::Event::Submitted => crate::panel::send(s, &event_key, tx),
            text_input::Event::Cancelled => crate::panel::escape(s, &event_key, tx),
            _ => {}
        })
        .build()
        .agent_node(
            NodeRole::Input,
            if value.is_empty() {
                PLACEHOLDER.to_string()
            } else {
                value.clone()
            },
        )
        // The node sits on the field's growing box, not on the field that
        // takes focus.
        .agent_focused(composer.input.is_focused());
    // The probe's width is what the flip measures against the compact field.
    let probe = el().h(0.0).w(0.0).child(
        text(value.lines().next().unwrap_or_default().to_string())
            .key(format!("{}/probe", key.scope()))
            .font(luma_ui::fonts::sans(
                text_input::TEXT_SIZE,
                luma_ui::fonts::REGULAR,
            ))
            .opacity(0.0),
    );

    let mut cluster = row()
        .key(format!("{}/cluster", key.scope()))
        .items_center()
        .gap(theme::SPACE_SM)
        .child(attach(key));
    if let Some(picker) = picker {
        cluster = cluster.child(picker);
    }
    // The picker and the gauge are both facts about the next request, and send
    // keeps the trailing edge.
    if let Some(gauge) = gauge {
        cluster = cluster.child(gauge);
    }
    cluster = cluster.child(send(key, action, theme));

    // Behind the pill is the transcript's tail (`panel::tail_cover`), blurred
    // already, so it is a tint and an edge. A drop shadow would paint *behind*
    // the translucent fill and show through as an inner glow.
    let mut pill = col()
        .key(format!("{}/pill", key.scope()))
        .w_full()
        .radius(luma_ui::radius::PILL)
        .clip_rounded(luma_ui::radius::PILL)
        .border_all(1.0, luma_ui::color::rgba(0xc7d2de17))
        .fill(luma_ui::color::rgba(0x08080826))
        .motion(luma_ui::motion::QUICK);
    if !luma_ui::glass::BACKDROP_BLUR_SUPPORTED {
        pill = pill.fill(theme.input_bg).border_all(1.0, theme.border);
    }
    // Files dragged over the panel land here.
    if composer.files.hovering {
        pill = pill.border_all(1.0, theme.text.alpha(theme.text.a * 0.5));
    }
    if let Some(chips) = crate::attachments::strip(s, p, theme) {
        pill = pill.child(chips);
    }
    // One stable tree shape across compact ↔ expanded so neither the field nor
    // the bottom-pinned cluster remounts during the spring morph.
    let compact_inner = theme::COMPACT_TOTAL_HEIGHT - theme::PILL_BORDER_V;
    let field_box = if expanded {
        col()
            .key(format!("{}/field-box", key.scope()))
            .w_full()
            .min_h(theme::TEXTAREA_MIN + theme::ACTIONS_ROW_HEIGHT)
            .pl(theme::SPACE_LG)
            .pr(theme::SPACE_LG)
            .pt(16.0)
            .pb(theme::ACTIONS_ROW_HEIGHT + theme::SPACE_XS)
            .child(field)
    } else {
        let right_pad = if cluster_w > 0.0 {
            cluster_w + 16.0
        } else {
            theme::SPACE_LG
        };
        col()
            .key(format!("{}/field-box", key.scope()))
            .w_full()
            .min_h(compact_inner)
            .pl(theme::SPACE_LG)
            .pr(right_pad)
            .pt(12.0)
            .pb(13.0)
            .child(field)
    };
    let cluster = if expanded {
        cluster.pin(None, None, Some(8.0 + CLUSTER_X_DELTA), Some(10.0))
    } else {
        cluster.pin(None, None, Some(8.0), Some(9.0))
    };
    let pill = pill.child(field_box).child(cluster);
    let mut entrance = luma_ui::motion::fade_quick(
        col()
            .key(format!("{}/entrance", key.scope()))
            .w_full()
            .pt(theme::SPACE_MD)
            .motion(luma_ui::motion::QUICK),
    )
    .child(probe)
    .child(pill);
    if let Some(notice) = crate::attachments::notice(p) {
        entrance = entrance.child(
            text(notice.clone())
                .font(luma_ui::fonts::sans(11.0, luma_ui::fonts::REGULAR))
                .color(theme.text_muted)
                .wrap()
                .px(theme::SPACE_LG)
                .pt(theme::SPACE_XS)
                .agent_node(NodeRole::Text, notice),
        );
    }
    entrance
}

/// How far the compact pill's controls sit further in than the expanded
/// pill's, so the two read as one cluster moving.
pub const CLUSTER_X_DELTA: f32 = 4.0;

fn attach(key: &PanelKey) -> El {
    let panel = key.clone();
    luma_ui::icon_button(IconName::Plus, Enabled::Yes)
        .key(format!("{}/attach", key.scope()))
        .on_press_tx(move |_: &mut Luma, tx| crate::attachments::choose(&panel, tx))
        .agent_node(NodeRole::Button, "Attach files")
        .el()
        .help("Attach a PDF, a picture or a text file")
}

fn send(key: &PanelKey, action: Action, theme: &Theme) -> El {
    let enabled = action != Action::Inert;
    // Dimmed only in its *fill*: fading the whole slug composited the dark
    // glyph away too.
    let mut button = el()
        .key(format!("{}/send", key.scope()))
        .size(theme::SEND_DIAMETER, theme::SEND_DIAMETER)
        .center()
        .radius(theme::SEND_DIAMETER / 2.0)
        .fill(if enabled {
            theme.text
        } else {
            theme.text.alpha(theme.text.a * 0.72)
        })
        .child(if action == Action::Stop {
            el().size(11.0, 11.0)
                .radius(luma_ui::radius::CHIP)
                .fill(theme.knockout)
        } else {
            IconName::ArrowUp.el(14.0).color(theme.knockout)
        });
    if enabled {
        let key = key.clone();
        button = button
            .cursor(Cursor::Pointer)
            .hover_brightness(0.85)
            .on_press_tx(move |s: &mut Luma, tx| match action {
                Action::Stop => crate::panel::cancel(s, &key, tx),
                Action::Send | Action::Steer => crate::panel::send(s, &key, tx),
                Action::Inert => {}
            });
    }
    button
        .agent_node(NodeRole::Button, action.label())
        .agent_disabled(!enabled)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suggestions_keep_an_unsent_draft_and_do_not_repeat() {
        let mut composer = Composer::new();
        composer.restore("Keep the colors");
        composer.suggest("Make the controls ");
        composer.suggest("Make the controls ");
        assert_eq!(composer.draft(), "Keep the colors\nMake the controls ");
    }

    #[test]
    fn only_an_idle_empty_composer_is_inert() {
        assert_eq!(Action::of(false, false, false), Action::Inert);
        assert_eq!(Action::of(false, true, false), Action::Send);
        assert_eq!(Action::of(false, false, true), Action::Send);
        assert_eq!(Action::of(true, true, false), Action::Steer);
        assert_eq!(Action::of(true, true, true), Action::Steer);
        assert_eq!(Action::of(true, false, false), Action::Stop);
        assert_eq!(Action::of(true, false, true), Action::Stop);
    }

    #[test]
    fn expanding_and_collapsing_share_no_boundary() {
        let capacity = 400.0;
        assert!(!flip(false, capacity, capacity, false));
        assert!(flip(true, capacity, capacity, false));
        let inside = capacity - theme::COLLAPSE_HYSTERESIS + 1.0;
        assert!(flip(true, inside, capacity, false));
        assert!(!flip(false, inside, capacity, false));
        assert!(!flip(
            true,
            capacity - theme::COLLAPSE_HYSTERESIS - 1.0,
            capacity,
            false
        ));
    }

    #[test]
    fn newlines_and_narrow_widths_force_expanded() {
        assert!(flip(false, 0.0, 400.0, true));
        assert!(flip(
            false,
            0.0,
            theme::MIN_COMPACT_INPUT_WIDTH - 1.0,
            false
        ));
        assert!(!flip(true, 0.0, 400.0, false));
    }

    #[test]
    fn the_pill_height_spans_the_declared_range() {
        assert!(theme::TEXTAREA_MIN < theme::TEXTAREA_MAX);
        assert_eq!(total_height(0.0), theme::COMPOSER_MIN_HEIGHT);
        assert_eq!(total_height(f32::MAX), theme::COMPOSER_MAX_HEIGHT);
        assert_eq!(
            total_height(text_input::LINE_HEIGHT),
            theme::COMPOSER_MIN_HEIGHT
        );
    }
}
