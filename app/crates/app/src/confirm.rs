use luma_core::Luma;
use luma_core::shell::Confirm;
use luma_ui::dialog::morph::{self, MorphSize};
use luma_ui::node::{AgentNode as _, Role};
use luma_ui::{float, fonts, glass};
use rune::{El, Tx, col, row, text};

/// A sentence's worth of width and two lines of height. Fixed, because the
/// prose is one sentence by construction.
const WIDTH: f32 = 400.0;
const HEIGHT: f32 = 176.0;

pub fn card(question: &Confirm) -> El {
    let verb = if question.destructive {
        float::btn_danger(&question.verb, "confirm-act")
    } else {
        float::btn(&question.verb, "confirm-act")
    };
    let answers = row()
        .justify_end()
        .gap(8.0)
        .child(
            float::btn("Cancel", "confirm-cancel").on_press(|s: &mut Luma| s.shell.overlay = None),
        )
        .child(verb.on_press_tx(|s: &mut Luma, tx: &mut Tx| s.confirmed(tx)));
    let body = col()
        .w_full()
        .h_full()
        .justify_between()
        .padding(20.0)
        .gap(16.0)
        .child(prose(&question.title, &question.body))
        .child(answers);
    morph::fixed_card("Confirm dialog", MorphSize::new(WIDTH, HEIGHT), body)
}

pub fn prose(title: &str, body: &str) -> El {
    col()
        .gap(8.0)
        .child(
            text(title)
                .wrap()
                .font(fonts::sans(15.0, fonts::REGULAR))
                .color(glass::ink(0.95))
                .agent_node(Role::Text, title.to_owned()),
        )
        .child(
            text(body)
                .wrap()
                .font(fonts::sans(13.0, fonts::REGULAR))
                .color(glass::ink(0.6))
                .agent_node(Role::Text, body.to_owned()),
        )
}
