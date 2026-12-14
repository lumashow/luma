//! The places are the field, so how much is left and which symbol cannot be
//! right are both on screen, and the value is in one place only.

use rune::{Cycle, El, el, row, text};

use crate::text_input::{CARET_BLINK_MS, Field, LINE_HEIGHT};
use luma_ui_base::{Borders as _, fonts, glass, ladder, radius};

const BLINK: &[(f32, f32)] = &[(0.0, 1.0), (0.5, 1.0), (0.5, 0.0), (1.0, 0.0)];

/// Each symbol in `typed` comes with whether it is one no code can hold.
/// `input` is unbuilt so the row can give it the keyboard on a press.
/// `accepting` is false while the code is being spent, when there is no next
/// place to type into.
pub fn places<S: 'static>(
    typed: &[(char, bool)],
    len: usize,
    split: Option<usize>,
    input: Option<Field<'_, S>>,
    accepting: bool,
) -> El {
    let focused = input.as_ref().is_some_and(Field::is_focused);
    let place = |index: usize| {
        let symbol = typed.get(index);
        let next = accepting && index == typed.len();
        let ink = if symbol.is_some_and(|(_, wrong)| *wrong) {
            ladder::danger()
        } else {
            ladder::foreground()
        };
        let mut place = row()
            .key(format!("place-{index}"))
            .size(44.0, 54.0)
            .center()
            .radius(radius::ROW)
            .fill(glass::ink(0.05))
            .border_all(1.0, glass::hairline(if next { 0.4 } else { 0.08 }));
        if let Some((symbol, _)) = symbol {
            place = place.child(
                text(symbol.to_string())
                    .font(fonts::sans(24.0, fonts::MEDIUM))
                    .color(ink),
            );
        }
        if next && focused {
            let period = 2.0 * CARET_BLINK_MS as f32 / 1000.0;
            place = place.child(
                el().key("caret")
                    .size(2.0, 26.0)
                    .radius(1.0)
                    .fill(ladder::foreground())
                    .cycle(Cycle {
                        period,
                        phase: 0.0,
                        stops: BLINK,
                        still: 1.0,
                        fps: 4.0 / period,
                    }),
            );
        }
        place
    };
    let mut places = row().center_y().gap(8.0);
    for index in 0..len {
        if split == Some(index) {
            places = places.child(el().size(10.0, 2.0).radius(1.0).fill(glass::hairline(0.25)));
        }
        places = places.child(place(index));
    }
    let Some(input) = input else {
        return places;
    };
    let focus = input.lens();
    // Clipped to nothing rather than made transparent, and pushed clear of
    // the clip so not even its own caret shows through. Rune focuses only a
    // field with a size, so the field keeps its own and sits out of the clip
    // box's flow.
    places
        .child(
            el().absolute(0.0, 0.0)
                .size(1.0, 1.0)
                .clip_rounded(0.0)
                .child(
                    el().absolute(8.0, 8.0)
                        .size(200.0, LINE_HEIGHT)
                        .child(input.build()),
                ),
        )
        .on_press(move |s: &mut S| focus(s).focus())
}
