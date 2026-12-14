use luma_core::Luma;
use luma_ui::node::{AgentNode as _, Role};
use luma_ui::{Enabled, fonts, ladder, mark};
use rune::{Color, Cycle, El, col, text};

use crate::door;

/// The splash mark's width: big enough to be the screen, small enough to read
/// as a wait rather than a title card.
const SPLASH_MARK_WIDTH: f32 = 96.0;
const SPLASH_LIT: f32 = 0.9;
const BREATHE_SECONDS: f32 = 3.0;

/// The breath, `1 - pulse_wave(phase)` between 0.55 and [`SPLASH_LIT`],
/// as opacity over the lit mark: sampled at eighths of the
/// period, `(0.55 + 0.35 * (0.5 + 0.5 * cos 2πp)) / 0.9`.
const BREATH: &[(f32, f32)] = &[
    (0.0, 1.0),
    (0.125, 0.9431),
    (0.25, 0.8056),
    (0.375, 0.6680),
    (0.5, 0.6111),
    (0.625, 0.6680),
    (0.75, 0.8056),
    (0.875, 0.9431),
    (1.0, 1.0),
];

/// No line under it. The wait is a beat or two, and a sentence there is read
/// as a status to watch. `label` is what scripts find the mark by.
///
/// The breath starts at full strength, so under reduced motion, where the
/// cycle holds still, the mark rests lit rather than dimmed.
pub(crate) fn splash(label: &'static str) -> El {
    col().grow(1.0).min_h(0.0).w_full().center().child(
        mark::lit(SPLASH_MARK_WIDTH)
            .color(Color::WHITE.alpha(SPLASH_LIT))
            .cycle(Cycle {
                period: BREATHE_SECONDS,
                phase: 0.0,
                stops: BREATH,
                still: 1.0,
                fps: 30.0,
            })
            .agent_node(Role::Text, label),
    )
}

pub(crate) fn refresh_error() -> El {
    col()
        .grow(1.0)
        .w_full()
        .items_center()
        .justify_center()
        .gap(16.0)
        .child(
            text("Could not reconnect to your account")
                .font(fonts::sans(16.0, fonts::REGULAR))
                .color(ladder::foreground())
                .agent_node(Role::Text, "Could not reconnect to your account"),
        )
        .child(
            luma_ui::button("Retry", Enabled::Yes)
                .key("retry-session")
                .on_press(door::refresh_session)
                .agent_node(Role::Button, "Retry")
                .el(),
        )
        .child(
            luma_ui::button("Sign in again", Enabled::Yes)
                .key("sign-in-again")
                .on_press_tx(|s: &mut Luma, tx| door::sign_in_again(s, tx))
                .agent_node(Role::Button, "Sign in again")
                .el(),
        )
}
