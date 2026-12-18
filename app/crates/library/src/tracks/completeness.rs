//! How finished a song's or a score's lighting is, as the backend estimates
//! it (`luma_lib::completeness`): a ring on the row, and under the pointer a
//! card that says what the ring means and that it is an estimate.

use std::f32::consts::FRAC_PI_2;
use std::sync::LazyLock;

use luma_core::Luma;
use luma_ui::node::{AgentNode as _, Role};
use luma_ui::{float, fonts, glass, progress};
use rune::{Color, El, ElementShader, ShaderSpec, Tx, col, el, row, text};

use super::{Tracks, page_mut};

/// Which row's gauge the pointer is on.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) enum Gauge {
    Song(String),
    Score(String),
}

impl Gauge {
    fn key(&self) -> String {
        match self {
            Gauge::Song(track) => format!("library/completeness/song/{track}"),
            Gauge::Score(score) => format!("library/completeness/score/{score}"),
        }
    }
}

const DIAMETER: f32 = 16.;
const STROKE: f32 = 2.;
/// Room round the ring for the pointer: a 16px target is one to hunt for.
const TARGET: f32 = DIAMETER + 6.;

/// The ring for `subject`, empty at 0 and whole at 1.
pub(crate) fn gauge(of: Gauge, completeness: f32, subject: &str) -> El {
    let key = of.key();
    el().key(key)
        .size(TARGET, TARGET)
        .center()
        .child(progress::ring(
            DIAMETER,
            STROKE,
            completeness,
            glass::ink(0.14),
            tint(completeness),
        ))
        .on_hover_change(move |s: &mut Luma, inside: bool, _: &mut Tx| {
            let Some(state) = page_mut(s) else {
                return;
            };
            if inside {
                state.gauge = Some(of.clone());
            } else if state.gauge.as_ref() == Some(&of) {
                state.gauge = None;
            }
        })
        .agent_node(
            Role::Text,
            format!("{subject} lighting completeness: {}", percent(completeness)),
        )
}

/// Warm amber where little is lit, through to a green that leans teal where
/// everything is: the same ramp for the ring and along the card's bar, so a
/// ring is the colour its bar ends on.
fn tint(completeness: f32) -> Color {
    let at = completeness.clamp(0.0, 1.0);
    // The hues between are yellows, which go to mustard unless they are
    // lighter than the ends.
    let middle = (at * std::f32::consts::PI).sin();
    glass::oklch(
        0.80 - 0.03 * at + 0.07 * middle,
        0.15 + 0.02 * middle,
        68.0 + 94.0 * at.powf(1.3),
    )
}

fn percent(completeness: f32) -> String {
    format!("{:.0}%", completeness.clamp(0.0, 1.0) * 100.0)
}

/// The card for the gauge the pointer is on, while its row is still listed.
pub(crate) fn card(s: &Luma, state: &Tracks) -> Option<El> {
    let gauge = state.gauge.as_ref()?;
    let completeness = match gauge {
        Gauge::Song(track) => s.songs.get(track)?.venue_completeness,
        Gauge::Score(score) => state.scores.as_ref()?.completeness(score)?,
    };
    let value = percent(completeness);
    let content = col()
        .padding(12.)
        .gap(8.)
        .child(
            text("Lighting completeness")
                .font(fonts::sans(12., fonts::SEMIBOLD))
                .color(glass::ink(0.95)),
        )
        .child(
            row()
                .items_center()
                .gap(10.)
                .child(bar(completeness))
                .child(
                    el().w(VALUE_WIDTH).items_end().child(
                        text(value.clone())
                            .font(fonts::mono(12., fonts::REGULAR))
                            .color(glass::ink(0.95))
                            .nowrap(),
                    ),
                ),
        )
        .child(
            text("AI estimate · may not be exact")
                .font(fonts::sans(10.5, fonts::REGULAR))
                .color(glass::ink(glass::TEXT_TERTIARY))
                .nowrap(),
        )
        .agent_node(Role::Card, format!("Lighting completeness {value}"));
    Some(float::hover_card(
        "library/completeness-card",
        &gauge.key(),
        content,
    ))
}

const BAR_WIDTH: f32 = 150.;
const BAR_HEIGHT: f32 = 8.;
/// The widest value, `100%`, so the bar does not move as the number changes.
const VALUE_WIDTH: f32 = 32.;

/// The whole ramp is laid across the whole bar and the value uncovers it
/// from the left, so a half-finished score shows the warm half and never a
/// squeezed copy of all of it.
fn bar(completeness: f32) -> El {
    const STOPS: usize = 8;
    let ramp: Vec<(f32, Color)> = (0..=STOPS)
        .map(|stop| stop as f32 / STOPS as f32)
        .map(|at| (at, tint(at)))
        .collect();
    let corner = BAR_HEIGHT / 2.;
    let filled = el()
        .w(BAR_WIDTH * completeness.clamp(0.0, 1.0))
        .h_full()
        .clip_rounded(corner)
        .child(
            el().absolute(0., 0.)
                .size(BAR_WIDTH, BAR_HEIGHT)
                .linear_gradient(FRAC_PI_2, ramp),
        )
        .shader(liquid());
    el().w(BAR_WIDTH)
        .h(BAR_HEIGHT)
        .radius(corner)
        .fill(glass::ink(0.10))
        .child(filled)
}

/// The bar's fill moves only while its card is up, which is the only time it
/// is in the tree: the shader's clock stops with it and an idle window draws
/// nothing. Under reduced motion it holds still.
fn liquid() -> ElementShader {
    static LIQUID: LazyLock<ShaderSpec> =
        LazyLock::new(|| ShaderSpec::new(include_str!("completeness.wgsl")));
    let still = luma_ui::runtime::Runtime::with(|runtime| runtime.reduced_motion);
    ElementShader::new(&*LIQUID).clock(!still)
}
