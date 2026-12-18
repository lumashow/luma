//! A message on its way out that cannot go yet: the conversation is still
//! opening, the track it is about has never been analysed, so the agent could
//! not hear it, or it was handed over during a turn that has not ended. It is
//! held by the panel, shown over the composer, and goes by itself.

use luma_core::Luma;
use luma_lib::agent::{AgentKind, Attachment, Comment, TurnContext};
use luma_ui::icons::IconName;
use luma_ui::node::{AgentNode as _, Role as NodeRole};
use luma_ui::{Enabled, float};
use rune::{El, Tx, col, row, text};

use crate::theme::{self, Theme};
use crate::{PanelKey, panel};

/// What a message waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wait {
    Opening,
    Analysis,
    Turn,
}

impl Wait {
    /// `opening` outranks: until the conversation is there, nothing can send.
    /// A running turn is redirected at once, since it is already at work —
    /// unless the message was handed over by that turn, and waits for its end.
    #[must_use]
    pub fn of(opening: bool, after_turn: bool, unheard: bool, streaming: bool) -> Option<Self> {
        if opening {
            Some(Self::Opening)
        } else if streaming {
            after_turn.then_some(Self::Turn)
        } else {
            unheard.then_some(Self::Analysis)
        }
    }
}

#[derive(Debug, Default, PartialEq)]
pub struct Message {
    pub text: String,
    pub comments: Vec<Comment>,
    pub attachments: Vec<Attachment>,
    /// What the writer was looking at as they sent it. `None` for a request
    /// the agent handed over, which is sent from the page it opened.
    pub context: Option<TurnContext>,
    /// Sent once the running turn has ended, never steered into it.
    pub after_turn: bool,
}

#[derive(Debug, Default)]
pub struct Outbox(Option<Message>);

impl Outbox {
    /// A second message before the first has gone joins it: they reach the
    /// chat together, in the order they were written, with what was on screen
    /// at the last.
    pub fn hold(&mut self, message: Message) {
        let held = self.0.get_or_insert_default();
        if !held.text.is_empty() && !message.text.is_empty() {
            held.text.push_str("\n\n");
        }
        held.text.push_str(&message.text);
        held.comments.extend(message.comments);
        held.attachments.extend(message.attachments);
        held.context = message.context.or(held.context.take());
        held.after_turn |= message.after_turn;
    }

    pub(crate) fn wait(&self, s: &Luma, opening: bool, streaming: bool) -> Option<Wait> {
        let message = self.0.as_ref();
        Wait::of(
            opening,
            message.is_some_and(|message| message.after_turn),
            message.is_some_and(|message| unheard(s, message)),
            streaming,
        )
    }

    pub fn take(&mut self) -> Option<Message> {
        self.0.take()
    }
}

/// Whether the track `message` is about is being analysed for the first time.
fn unheard(s: &Luma, message: &Message) -> bool {
    let scope = match &message.context {
        Some(context) => context.scope.clone(),
        None => s.workspace.active().map(crate::scope),
    };
    scope.is_some_and(|scope| {
        scope.agent_kind == AgentKind::TrackCopilot && s.tracks.unheard(&scope.subject_id)
    })
}

pub(crate) fn card(
    outbox: &Outbox,
    wait: Option<Wait>,
    key: &PanelKey,
    theme: &Theme,
) -> Option<El> {
    let message = outbox.0.as_ref()?;
    // Short enough to read whole beside the buttons at the panel's usual width.
    let when = match wait? {
        Wait::Opening => "Sends in a moment",
        Wait::Analysis => "Sends after analysis",
        Wait::Turn => "Sends when this reply ends",
    };
    let said = match (message.text.as_str(), message.comments.len()) {
        ("", 0) => message
            .attachments
            .iter()
            .map(Attachment::name)
            .collect::<Vec<_>>()
            .join(", "),
        ("", 1) => "1 comment".to_string(),
        ("", count) => format!("{count} comments"),
        (said, _) => said.to_string(),
    };
    let line = |words: String, color| {
        text(words.clone())
            .font(luma_ui::fonts::sans(12.0, luma_ui::fonts::REGULAR))
            .color(color)
            .truncate()
            .agent_node(NodeRole::Text, words)
    };
    let mut strip = row()
        .w_full()
        .items_center()
        .gap(theme::SPACE_SM)
        .pl(theme::SPACE_MD)
        .pr(theme::SPACE_XS)
        .py(theme::SPACE_XS)
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .child(line(said, theme.text))
                .child(line(when.to_string(), theme.text_muted)),
        );
    if wait == Some(Wait::Analysis) {
        let key = key.clone();
        strip = strip.child(
            luma_ui::button("Send now", Enabled::Yes)
                .key(format!("{}/send-now", key.scope()))
                .on_press_tx(move |s: &mut Luma, tx: &mut Tx| panel::send_now(s, &key, tx))
                .agent_node(NodeRole::Button, "Send now")
                .el(),
        );
    }
    let key_back = key.clone();
    strip = strip.child(
        luma_ui::icon_button(IconName::Close, Enabled::Yes)
            .key(format!("{}/unsend", key.scope()))
            .on_press(move |s: &mut Luma| panel::take_back(s, &key_back))
            .agent_node(NodeRole::Button, "Back to the composer")
            .el(),
    );
    Some(
        col()
            .key(format!("{}/outbox", key.scope()))
            .pt(theme::SPACE_MD)
            // Gone from the sent message's first frame, as waiting comments are.
            .transition(rune::Transition::none())
            .child(float::frosted_card(strip)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(text: &str) -> Message {
        Message {
            text: text.into(),
            comments: Vec::new(),
            attachments: Vec::new(),
            context: None,
            after_turn: false,
        }
    }

    #[test]
    fn a_first_message_waits_for_the_track_and_a_redirect_does_not() {
        assert_eq!(Wait::of(false, false, true, false), Some(Wait::Analysis));
        assert_eq!(Wait::of(false, false, true, true), None);
        assert_eq!(Wait::of(false, false, false, false), None);
        assert_eq!(Wait::of(true, false, true, false), Some(Wait::Opening));
    }

    #[test]
    fn a_handed_over_request_waits_for_the_turn_that_handed_it() {
        assert_eq!(Wait::of(false, true, false, true), Some(Wait::Turn));
        assert_eq!(Wait::of(false, true, false, false), None);
        assert_eq!(Wait::of(true, true, false, true), Some(Wait::Opening));
    }

    #[test]
    fn a_message_joining_a_handed_over_request_waits_with_it() {
        let mut outbox = Outbox::default();
        outbox.hold(Message {
            after_turn: true,
            ..said("Build the show.")
        });
        outbox.hold(said("Keep it blue."));
        assert!(outbox.take().unwrap().after_turn);
    }

    #[test]
    fn messages_held_together_go_once_and_in_order() {
        let mut outbox = Outbox::default();
        outbox.hold(said("Make a show."));
        outbox.hold(said("Keep it blue."));
        assert_eq!(outbox.take(), Some(said("Make a show.\n\nKeep it blue.")));
        assert_eq!(outbox.take(), None);
    }

    /// A handed-over request names no place, so it leaves alone the one a
    /// held message was written at.
    #[test]
    fn a_held_message_keeps_what_was_on_screen_as_it_was_last_written() {
        let at = |comment: &str| {
            Some(TurnContext {
                scope: None,
                page: None,
                moved_from: None,
                editor: None,
                perform: None,
                comments: vec![Comment {
                    text: comment.into(),
                    cursor: None,
                    clips: Vec::new(),
                    clips_omitted: 0,
                }],
            })
        };
        let mut outbox = Outbox::default();
        for context in [at("intro"), at("drop"), None] {
            outbox.hold(Message {
                context,
                ..said("Make this blue.")
            });
        }
        assert_eq!(outbox.take().unwrap().context, at("drop"));
    }
}
