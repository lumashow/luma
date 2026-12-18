use luma_core::{Event, Luma};
use luma_lib::agent::Comment;
use luma_ui::float::{self, Corner, Dismiss};
use luma_ui::node::{AgentNode as _, Role};
use luma_ui::text_input::{self, TextInput};
use rune::{El, Tx, col, el, row, text};

use crate::editor::Editor;
use crate::timeline_menu::LanePress;

const PLACEHOLDER: &str = "Add a comment…";
pub(crate) const FIELD_KEY: &str = "arrange/comment-field";
const WIDTH: f32 = 360.;
const MAX_LINES: f32 = 8.;
const BUTTON: f32 = 32.;

/// The draft's text is in [`crate::Arrange::comment_field`]: a field's lens
/// cannot fail, and the editor can.
pub(crate) struct CommentDraft {
    about: Comment,
    /// In window space.
    at: [f32; 2],
}

pub(crate) fn field() -> TextInput {
    TextInput::composer(PLACEHOLDER, MAX_LINES * text_input::LINE_HEIGHT)
}

pub(crate) fn open(s: &mut Luma, press: &LanePress) {
    let opened = crate::with_active(s, |editor| {
        editor.timeline_menu = None;
        editor.select_under(press);
        editor.comment = Some(CommentDraft {
            about: Comment::at(editor.agent_context()),
            at: press.at,
        });
    });
    if opened.is_some() {
        let field = &mut crate::arrange(s).comment_field;
        field.set_text("");
        field.focus();
    }
}

pub(crate) fn dismiss(s: &mut Luma) -> bool {
    let dropped = crate::with_active(s, |editor| editor.comment.take().is_some()).unwrap_or(false);
    if dropped {
        crate::arrange(s).comment_field.blur();
    }
    dropped
}

fn enter(s: &mut Luma, tx: &mut Tx) {
    let text = crate::arrange_ref(s)
        .comment_field
        .text()
        .trim()
        .to_string();
    if text.is_empty() {
        return;
    }
    let Some(editor) = crate::active(s) else {
        return;
    };
    let Some(draft) = &editor.comment else {
        return;
    };
    let comment = Comment {
        text,
        ..draft.about.clone()
    };
    let (target, send) = (editor.target(), editor.send_comments);
    dismiss(s);
    s.shell.agent_hidden = false;
    s.emit(
        Event::Comment {
            target,
            comment,
            send,
        },
        tx,
    );
}

pub(crate) fn popup(s: &Luma, editor: &Editor) -> Option<El> {
    let draft = editor.comment.as_ref()?;
    let send = editor.send_comments;
    let input = &crate::arrange_ref(s).comment_field;
    let words = input.text().to_string();
    let ready = !words.trim().is_empty();
    let label = if send { "Send" } else { "Add" };
    let field = el()
        .grow(1.)
        .min_w(0.)
        .py((BUTTON - text_input::LINE_HEIGHT) / 2.)
        .child(
            input
                .view(|s: &mut Luma| &mut crate::arrange(s).comment_field)
                .key(FIELD_KEY)
                .on_event(|s: &mut Luma, event, tx| match event {
                    text_input::Event::Submitted => enter(s, tx),
                    text_input::Event::Cancelled => {
                        dismiss(s);
                    }
                    _ => {}
                })
                .build(),
        )
        .agent_node(
            Role::Input,
            if words.is_empty() {
                PLACEHOLDER.to_string()
            } else {
                words
            },
        );
    let mut button = float::btn_primary(label)
        .key("arrange/comment-enter")
        .size(64., BUTTON)
        .radius(BUTTON / 2.)
        .instant_changes()
        .agent_disabled(!ready);
    if ready {
        button = button.on_press_tx(enter);
    } else {
        button = button.opacity(float::INERT_OPACITY);
    }
    let pill = float::frosted_plate(
        BUTTON / 2. + 6.,
        luma_ui::glass::overlay(),
        row()
            .w(WIDTH)
            .items_end()
            .gap(8.)
            .pl(18.)
            .pr(6.)
            .py(6.)
            .instant_changes()
            .child(field)
            .child(button),
    );
    let at_once = float::frosted_pill(
        row()
            .key("arrange/comment-send-now")
            .h(BUTTON)
            .items_center()
            .gap(8.)
            .pl(10.)
            .pr(14.)
            .cursor(rune::Cursor::Pointer)
            .child(float::checkbox(send))
            .child(
                text("Send immediately")
                    .font(luma_ui::fonts::sans(12.5, luma_ui::fonts::REGULAR).lh(18.)),
            )
            // The checkbox leaves the caret in the field.
            .on_press_tx(|s: &mut Luma, tx| {
                crate::with_active(s, |editor| editor.send_comments = !editor.send_comments);
                crate::arrange(s).comment_field.focus();
                tx.focus(FIELD_KEY, false);
            })
            .agent_node(Role::Checkbox, "Send immediately")
            .agent_focused(send),
    );
    Some(float::plates_at(
        "timeline-comment",
        (draft.at[0].round(), draft.at[1].round()),
        // Up from the press: the lanes are at the window's foot, and the pill
        // grows as it is typed in.
        Corner::BottomLeft,
        Dismiss::on_press_out(|s: &mut Luma, _| {
            dismiss(s);
        }),
        col()
            .items_start()
            .gap(6.)
            .child(pill)
            .child(at_once)
            .agent_node(Role::Card, "Add to chat"),
    ))
}
