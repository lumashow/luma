//! # What it measures
//!
//! Not a running total over the thread — a turn resends the whole
//! conversation, so the newest request's prompt already **is** the thread,
//! and summing steps would count every earlier turn once per turn that
//! followed it.
//!
//! The prompt is [`RequestUsage::prompt_tokens`], not `input_tokens`: cached
//! prefix tokens are context the model read, and on a warm thread they are
//! nearly all of it. See that method for why a gauge fed from `input_tokens`
//! reads near-empty right up to the limit.
//!
//! # Where it comes from
//!
//! `luma_lib::agent::apply` writes each step's accounting into the durable
//! `data-pi-message` part, and `Transcript::last_request` reads the newest
//! one back — so a thread reopened tomorrow shows exactly what it showed
//! while it streamed, with no state kept beside the transcript to fall out
//! of step with it.
//!
//! # Why a ring
//!
//! It is a *background* fact. A ring at the text's own height says "there is a
//! ceiling and you are here" in the space of a glyph, and says nothing louder
//! until it has something louder to say — which is [`HOT`], where the fill
//! takes the danger hue.

use luma_core::Luma;
use luma_lib::agent::RequestUsage;
use luma_ui::float::{self, Dismiss};
use luma_ui::node::{AgentNode as _, Role as NodeRole};
use luma_ui::{Enabled, fonts};
use rune::{El, LineCap, Shape, Tx, row, text};

use crate::PanelKey;
use crate::panel::set_usage_open;
use crate::theme::{self, Theme};

/// A glyph's height: it reads as punctuation on the status line, not as a
/// control sitting on it.
pub const DIAMETER: f32 = 14.0;
/// Track and fill share one width — a fill heavier than its track reads as a
/// slider handle, and this is not draggable.
const STROKE: f32 = 1.5;
const HOT: f32 = 0.8;
/// Enough that the polyline's corners fall below a physical pixel at this
/// diameter.
const SEGMENTS: usize = 48;

pub fn gauge(_s: &Luma, key: &PanelKey, request: &RequestUsage, open: bool, theme: &Theme) -> El {
    let fraction = request.fraction();
    let label = match fraction {
        Some(fraction) => format!("Context {}%", percent(fraction)),
        None => "Context usage".to_string(),
    };
    let trigger = format!("{}/chat-context-gauge", key.scope());
    let clicked = key.clone();
    let button = luma_ui::button("", Enabled::Yes)
        .key(trigger.clone())
        .map(|el| {
            el.size(DIAMETER + 8.0, DIAMETER + 8.0)
                .padding(0.0)
                .center()
                .child(ring(fraction, theme))
        })
        // A pointer press on the open gauge lands outside its card, so the
        // card's dismissal swallows it and this press never runs; the toggle
        // only sees the open state from the keyboard.
        .on_press(move |s: &mut Luma| set_usage_open(s, &clicked, !open))
        .agent_node(NodeRole::Button, label);
    if open {
        let dismissed = key.clone();
        float::mount(float::anchored_above(
            format!("{}/chat-context-card", key.scope()),
            &trigger,
            Dismiss::on_press_out(move |s: &mut Luma, _: &mut Tx| {
                set_usage_open(s, &dismissed, false)
            }),
            card(request, theme),
        ));
    }
    button.el()
}

/// Painted with no tween: a gauge that animated toward its new value would be
/// showing a number that was never true.
fn ring(fraction: Option<f32>, theme: &Theme) -> El {
    // Track `border_strong`, fill `text`: the pair has to read as *two* values
    // at a 1.5px stroke on a 14px circle, and at that width a muted fill sits
    // close enough to the track that the arc's end goes hunting. The fill is
    // ink, so it takes the foreground; the track is structure, so it stays on
    // the border family.
    //
    // `border_strong`, not `border`: a hairline meant to separate two lit
    // surfaces disappears entirely when it is the only thing on a dark ground,
    // and a gauge whose empty half is invisible cannot be read as a fraction —
    // it reads as an arc of unknown span. Measured at 1.5px on the panel's
    // ground, `border` (8% white) lands within noise of the ground itself.
    let radius = (DIAMETER - STROKE) / 2.0;
    let center = [DIAMETER / 2.0, DIAMETER / 2.0];
    let mut shape = Shape::new().stroke_with(
        arc(center, radius, 1.0),
        false,
        STROKE,
        LineCap::Butt,
        theme.border_strong,
    );
    if let Some(fraction) = fraction.filter(|fraction| *fraction > 0.0) {
        let color = if fraction >= HOT {
            theme.danger
        } else {
            theme.text
        };
        shape = shape.stroke_with(
            arc(center, radius, fraction),
            false,
            STROKE,
            LineCap::Butt,
            color,
        );
    }
    rune::canvas(shape).size(DIAMETER, DIAMETER)
}

/// Points along `turns` of a circle from twelve o'clock, clockwise — the
/// direction a reader expects a dial to fill.
fn arc(center: [f32; 2], radius: f32, turns: f32) -> Vec<[f32; 2]> {
    let turns = turns.clamp(0.0, 1.0);
    // At least one segment, so a fraction too small to round to a segment
    // still paints a mark rather than vanishing.
    let steps = ((SEGMENTS as f32 * turns).ceil() as usize).max(1);
    (0..=steps)
        .map(|step| {
            let theta = std::f32::consts::TAU * turns * (step as f32 / steps as f32)
                - std::f32::consts::FRAC_PI_2;
            [
                center[0] + radius * theta.cos(),
                center[1] + radius * theta.sin(),
            ]
        })
        .collect()
}

/// Every row the provider reported, in the order the money is spent. The
/// window and the model are last because they are the *denominator* — a reader
/// who only wants the fraction already has it, in the ring they are pointing at.
fn card(request: &RequestUsage, theme: &Theme) -> El {
    let usage = request.usage;
    let mut rows = vec![
        ("Input", tokens(usage.input_tokens)),
        ("Cache read", tokens(usage.cache_read_input_tokens)),
        ("Cache write", tokens(usage.cache_creation_input_tokens)),
        ("Output", tokens(usage.output_tokens)),
        ("Prompt", tokens(request.prompt_tokens())),
    ];
    rows.push((
        "Window",
        request
            .context_window
            .map_or_else(|| "—".to_string(), tokens),
    ));
    rows.push((
        "Model",
        request
            .model
            .clone()
            .unwrap_or_else(|| "Not reported".to_string()),
    ));
    if let Some(duration) = request.duration {
        rows.push(("Took", elapsed(duration)));
    }
    float::popover_card()
        .min_w(196.0)
        .padding(theme::SPACE_MD)
        .gap(theme::SPACE_XS)
        .children(
            rows.into_iter()
                .map(|(label, value)| usage_row(label, &value, theme)),
        )
}

/// Right-aligned and mono together are what let the eye read the column as
/// numbers — a proportional face puts every digit at its own width, so a stack
/// of counts stops lining up at the thousands.
fn usage_row(label: &'static str, value: &str, theme: &Theme) -> El {
    row()
        .items_center()
        .justify_between()
        .gap(theme::SPACE_LG)
        .child(float::label(label).color(theme.text_faint))
        .child(
            text(value.to_string())
                .font(fonts::mono(11.0, fonts::REGULAR))
                .color(theme.text)
                // Named `LABEL VALUE` so one automation node carries the pair:
                // a driver reading a bare "626,800" out of the tree cannot say
                // which row it fell out of.
                .agent_node(NodeRole::Text, format!("{label} {value}")),
        )
}

/// A six-figure token count read as one run of digits is a number nobody
/// checks.
fn tokens(count: impl Into<u64>) -> String {
    let digits = count.into().to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// Sub-second in milliseconds, past that in seconds to one decimal — the two
/// scales a single request actually lands in.
fn elapsed(duration: std::time::Duration) -> String {
    let ms = duration.as_millis();
    if ms < 1_000 {
        format!("{ms} ms")
    } else {
        format!("{:.1} s", duration.as_secs_f32())
    }
}

/// A gauge that rounded 99.6% up to 100 would say "full" while the next turn
/// still fits.
fn percent(fraction: f32) -> u32 {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let percent = (fraction.clamp(0.0, 1.0) * 100.0) as u32;
    percent
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_are_grouped_in_threes_from_the_right() {
        assert_eq!(tokens(0_u64), "0");
        assert_eq!(tokens(999_u64), "999");
        assert_eq!(tokens(1_000_u64), "1,000");
        assert_eq!(tokens(176_048_u64), "176,048");
        assert_eq!(tokens(1_000_000_u64), "1,000,000");
    }

    #[test]
    fn a_duration_reads_in_the_unit_it_landed_in() {
        assert_eq!(elapsed(std::time::Duration::from_millis(7)), "7 ms");
        assert_eq!(elapsed(std::time::Duration::from_millis(999)), "999 ms");
        assert_eq!(elapsed(std::time::Duration::from_millis(1_000)), "1.0 s");
        assert_eq!(elapsed(std::time::Duration::from_millis(7_500)), "7.5 s");
    }

    #[test]
    fn the_percent_floors() {
        assert_eq!(percent(0.0), 0);
        assert_eq!(percent(0.996), 99);
        assert_eq!(percent(1.0), 100);
        assert_eq!(percent(1.4), 100);
    }

    /// A gauge that vanished at 1% would be indistinguishable from a gauge
    /// that had no reading at all.
    #[test]
    fn the_arc_starts_at_the_top_and_never_collapses_to_nothing() {
        let center = [0.0, 0.0];
        let quarter = arc(center, 10.0, 0.25);
        let first = quarter.first().expect("an arc has a start");
        assert!(first[0].abs() < 0.001, "starts on the vertical");
        assert!(first[1] < 0.0, "starts above the centre");
        let last = quarter.last().expect("an arc has an end");
        assert!(last[0] > 0.0, "a quarter turn ends to the right");
        assert!(arc(center, 10.0, 0.0001).len() >= 2, "still a line");
    }
}
