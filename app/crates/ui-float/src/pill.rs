//! The capsules' home is the sign-in screen, which has no surface of its own: the
//! app's ground edge to edge and one centred column. `float`'s buttons are
//! sized to ride inside a card's bands, and a 32px button alone in an empty
//! window reads as a fragment that lost its card, so the capsule is its own
//! step: one width, one height, fully rounded.
//!
//! There is exactly one of each. A second emphasised capsule would mean two
//! primary actions, which is a design bug rather than a missing function. The
//! emphasised fill is `float`'s: a white plate with near-black text is a
//! statement about ink, and it must not drift between the tiers.

use rune::{Color, Cursor, El, Span, row, text};

use crate::float;
use luma_ui_base::{Borders as _, Control, Enabled, fonts, glass, instant_paint, ladder, radius};

/// Every capsule on the screen, the field included, so the stack reads as one
/// object seen from the front.
pub const WIDTH: f32 = 380.0;

/// A step above a [`choice`], so a page's one action leads without standing a
/// head taller than what it sits among. [`radius::PILL`] is at least half of
/// it, which is what makes the shape a capsule.
pub const HEIGHT: f32 = 42.0;

pub const GAP: f32 = 16.0;

/// Wider than [`GAP`]: the stack is one group, and the heading is not in it.
pub const HEAD_GAP: f32 = 24.0;

/// A half step above the card tier's 13, and the size a [`choice`] carries,
/// so a page of choices and the capsule under them are one scale.
const LABEL: f32 = 13.5;

fn capsule() -> El {
    row().w(WIDTH).h(HEIGHT).items_center().radius(radius::PILL)
}

fn words(label: impl Into<String>, weight: f32, color: Color) -> El {
    text(label).font(fonts::sans(LABEL, weight)).color(color)
}

/// One per route, or the route has no primary action.
///
/// [`Enabled::No`] is a *recessed* plate rather than the white one at low
/// opacity: fading a 380-wide plate fades its dark label with it, so the one
/// word the capsule exists to say goes first. A plate that steps down and a
/// label that stays legible says "not yet".
pub fn primary(label: impl Into<String>, enabled: Enabled) -> Control {
    let plate = instant_paint(capsule()).justify_center().gap(8.0).px(20.0);
    let plate = match enabled {
        Enabled::Yes => float::btn_primary_paint(plate.cursor(Cursor::Pointer)).child(words(
            label,
            fonts::MEDIUM,
            ladder::background(),
        )),
        Enabled::No => plate.fill(glass::ink(0.13)).child(words(
            label,
            fonts::MEDIUM,
            ladder::foreground_alpha(0.38),
        )),
    };
    Control::new(plate, enabled)
}

/// An outline rather than a dimmer plate: the pair sits on bare ground, and
/// two fills a value apart would read as one control drawn twice.
pub fn secondary(label: impl Into<String>) -> El {
    instant_paint(capsule())
        .justify_center()
        .gap(8.0)
        .cursor(Cursor::Pointer)
        .px(20.0)
        .border_all(1.0, glass::hairline(0.16))
        .hover_fill(glass::ink(0.06))
        .child(words(label, fonts::MEDIUM, ladder::foreground_alpha(0.92)))
}

/// Taken is [`primary`]'s white
/// plate, so a choice reads from across the room.
pub fn choice(label: impl Into<String>, taken: bool) -> El {
    let shape = row()
        .h(CHOICE_HEIGHT)
        .px(16.0)
        .items_center()
        .radius(radius::PILL)
        .cursor(Cursor::Pointer);
    if taken {
        float::btn_primary_paint(shape).child(words(label, fonts::MEDIUM, ladder::background()))
    } else {
        instant_paint(shape)
            .border_all(1.0, glass::hairline(0.22))
            .hover_fill(glass::ink(0.08))
            .child(words(label, fonts::MEDIUM, ladder::foreground_alpha(0.92)))
    }
}

pub const CHOICE_HEIGHT: f32 = 36.0;

pub fn field() -> El {
    capsule()
        .px(22.0)
        .fill(glass::ink(0.04))
        .border_all(1.0, glass::hairline(0.12))
}

/// The quietest way off a screen: a word, not a control. Below the capsules,
/// never among them.
pub fn link(label: impl Into<String>) -> El {
    let label = label.into();
    let underline = Span {
        start: 0,
        end: label.len() as u32,
        underline: Some(ladder::foreground_alpha(0.30)),
        ..Span::default()
    };
    text(label)
        .font(fonts::sans(12.5, fonts::REGULAR))
        .spans(vec![underline])
        .color(ladder::foreground_alpha(0.50))
        .hover_group()
        .group_color(ladder::foreground_alpha(0.85))
        .cursor(Cursor::Pointer)
}
