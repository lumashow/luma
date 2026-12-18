//! The Light chip where no light worker is installed: it opens a glimpse of
//! light made from the music, and nothing to set. The beams move only while
//! it is open, so a closed chip draws nothing.

use std::f32::consts::PI;

use luma_core::Luma;
use luma_core::workspace::Target;
use luma_ui::float::{self, Dismiss};
use luma_ui::node::{AgentNode as _, Role};
use luma_ui::{fonts, glass, ladder};
use rune::{Beat, Color, Easing, El, Sequence, col, el, text};

use crate::backend;

const WIDTH: f32 = 244.;
const SKY: f32 = 92.;
const SKY_RADIUS: f32 = 8.;
const BEAM_WIDTH: f32 = 18.;
const BEAM_LENGTH: f32 = 150.;

const TITLE: &str = "Light that listens";
const LINE: &str = "Soon, Luma lights any song as it plays, from nothing but the sound.";

/// `key` is the chip's, which the glimpse hangs from.
pub fn chip(open: bool, key: &str, target: &Target) -> El {
    if open {
        let close = target.clone();
        float::mount(float::anchored_below(
            format!("{key}-glimpse"),
            key,
            Dismiss::on_press_out(move |s: &mut Luma, _| backend::toggle_light_menu(s, &close)),
            card(),
        ));
    }
    let toggle = target.clone();
    float::picker_chip("Light", &["Light"])
        .key(key)
        .on_press(move |s: &mut Luma| backend::toggle_light_menu(s, &toggle))
        .agent_node(Role::Button, "Light")
}

fn card() -> El {
    col()
        .w(WIDTH)
        .padding(4.)
        .gap(10.)
        .child(sky())
        .child(
            col()
                .px(8.)
                .pb(8.)
                .gap(4.)
                .child(
                    text(TITLE)
                        .font(fonts::sans(13., fonts::MEDIUM))
                        .color(ladder::foreground())
                        .agent_node(Role::Text, TITLE),
                )
                .child(
                    text(LINE)
                        .font(fonts::sans(12., fonts::REGULAR))
                        .color(glass::ink(glass::TEXT_SECONDARY))
                        .wrap()
                        .agent_node(Role::Text, LINE),
                ),
        )
        .agent_node(Role::Card, "Light")
}

/// A dark stage in haze: a warm glow on the floor and three beams sweeping
/// through it, each on its own slow clock so they never fall into step.
fn sky() -> El {
    let haze = el()
        .absolute(0., 0.)
        .w_full()
        .h(SKY)
        .radial_gradient(
            [0.5, 1.15],
            [WIDTH * 0.55, SKY * 0.9],
            [
                (0., glass::oklch(0.62, 0.12, 40.).alpha(0.55)),
                (0.55, glass::oklch(0.45, 0.10, 330.).alpha(0.18)),
                (1., Color::TRANSPARENT),
            ],
        )
        .sequence(Sequence::new(BREATH).repeating());
    el().w_full()
        .h(SKY)
        .radius(SKY_RADIUS)
        .clip_rounded(SKY_RADIUS)
        .fill(glass::oklch(0.13, 0.02, 285.))
        .child(haze)
        .child(beam(0.22, glass::oklch(0.80, 0.10, 290.), SWAY_LEFT))
        .child(beam(0.50, glass::oklch(0.92, 0.03, 250.), SWAY_MIDDLE))
        .child(beam(0.78, glass::oklch(0.78, 0.12, 200.), SWAY_RIGHT))
}

/// A beam hung at `across` of the width, turning about its top.
fn beam(across: f32, color: Color, sway: &'static [Beat]) -> El {
    el().absolute(WIDTH * across - BEAM_WIDTH / 2., -6.)
        .w(BEAM_WIDTH)
        .h(BEAM_LENGTH)
        .origin(0.5, 0.)
        .linear_gradient(
            PI,
            [
                (0., color.alpha(0.70)),
                (0.45, color.alpha(0.22)),
                (1., Color::TRANSPARENT),
            ],
        )
        .blur(5.)
        .sequence(Sequence::new(sway).repeating())
}

const fn turn(at: f64, radians: f32) -> Beat {
    Beat::new(at).rotate(radians).easing(Easing::EASE_IN_OUT)
}

const SWAY_LEFT: &[Beat] = &[turn(0., 0.30), turn(4.6, -0.10), turn(9.2, 0.30)];
const SWAY_MIDDLE: &[Beat] = &[turn(0., -0.18), turn(3.7, 0.22), turn(7.4, -0.18)];
const SWAY_RIGHT: &[Beat] = &[turn(0., -0.32), turn(5.3, 0.06), turn(10.6, -0.32)];

const BREATH: &[Beat] = &[
    Beat::new(0.).opacity(0.65),
    Beat::new(3.).opacity(1.).easing(Easing::EASE_IN_OUT),
    Beat::new(6.).opacity(0.65).easing(Easing::EASE_IN_OUT),
];
